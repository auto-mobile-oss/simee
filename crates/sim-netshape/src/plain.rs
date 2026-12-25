//! Plain HTTP through the proxy, routed request by request (#1823). A client keeps one connection
//! to the proxy for requests to many origins, each named in absolute form (`GET http://host/x`),
//! so the proxy reads every request head: one for the open upstream's host and port goes on to it
//! in origin form, its body (`Content-Length` or chunked) after it; one for another origin waits
//! until every response sent so far has reached the client, then the upstream is closed and the
//! new origin dialed. Each upstream is a segment with its own profile, watcher, mocker and flows,
//! all under the new origin's name.
//!
//! One upstream at a time, not one per origin: the client reads responses in request order, so a
//! second upstream couldn't answer before the first finished anyway, and keeping idle ones open
//! would hold sockets (and an origin's keep-alive slot) for a connection that may never come back.
//!
//! The responses are counted from what reaches the client (an [`H1`] watcher that keeps no
//! bodies), not from what the origin sends, so a request a mock rule answers counts like one the
//! origin did. Only a `101 Switching Protocols` that reached the client hands the rest of the
//! connection to the upstream unchanged; responses the counter can't read close the connection,
//! as do a request head past 64 KiB (431), one that can't be read (400) and a body that could be
//! framed two ways (400): a byte the proxy can't place never goes to an upstream it might not be
//! meant for.
//!
//! A breakpoint holding a request (#709) keeps the client's direction from reading the client, so
//! each segment's breakpoints go through a [`breakpoint::Conn`] whose reader takes the client's
//! side while a request is held (#1835): a client that closes then ends the hold at once, as over
//! decrypted HTTP/1.1 (`mitm.rs`'s `take_over`), and what it pipelined meanwhile is kept, in
//! order, for the requests after it.
//!
//! Plain TCP can't tell a client that half-closes (shuts its write side, then waits for the
//! response) from one that is gone without writing to it, so while a request is held, the end
//! of the client's bytes means it went away: the hold ends at once and the client gets no answer
//! from the origin. HTTP/1.1 clients that half-close with a request outstanding are rare, and a
//! client that leaves while held is the case #1835 is about. Outside a hold, a half-close is
//! relayed as before: the upstream's write side closes and the responses still owed reach the
//! client. A hold the proxy itself ended (a relay failed, or it refused a request) says so, not
//! that the client closed.
//!
//! When the client's socket can't be cloned for a reader, the segment's breakpoint connection
//! takes none: a held request then waits in the client's direction until it is let go, as
//! before.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::breakpoint;
use crate::capture::{Watcher, header};
use crate::h1::{Framing, H1, body_step, framing, take_head};
use crate::proxy::{Flow, Mocking, Shared, Watch, connect_and_tunnel, dial, split_host, split_uri, turnaround};

/// The longest request head read; a longer one is answered 431.
const MAX_HEAD: usize = 64 * 1024;

/// The longest the relay waits, with nothing reaching the client, for the responses it owes
/// before it changes upstream or closes: the longest a mock rule's delay or a breakpoint holds an
/// answer, and a margin to write it ([`crate::proxy::HOLD_BOUND`]). Then the connection closes.
const ANSWER_IDLE: Duration = crate::proxy::HOLD_BOUND;

const BAD_REQUEST: &[u8] = b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const TOO_LARGE: &[u8] = b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

/// One request head as the client sent it.
pub(crate) struct Request {
    method: String,
    target: String,
    version: String,
    headers: Vec<(String, String)>,
    /// The head's bytes, as sent (absolute form): what the watcher sees.
    raw: Vec<u8>,
}

impl Request {
    /// The origin it names in absolute form, if it does.
    fn origin(&self) -> Option<(String, u16, String)> {
        if self.method.eq_ignore_ascii_case("CONNECT") { None } else { split_uri(&self.target) }
    }

    /// Makes `Host` name the absolute URI's authority when it names another (or is missing), as
    /// RFC 9112 3.2.2 says a proxy does: the routing, the request the origin gets and the flow
    /// the watcher logs then agree.
    fn fix_host(&mut self) {
        let Some(rest) = self.target.strip_prefix("http://") else { return };
        let authority = rest.find('/').map_or(rest, |i| &rest[..i]).to_owned();
        let hosts: Vec<&str> = self.headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case("host")).map(|(_, v)| v.as_str()).collect();
        if hosts.len() == 1 && hosts[0].eq_ignore_ascii_case(&authority) {
            return;
        }
        let text = String::from_utf8_lossy(&self.raw).into_owned();
        let mut lines = text.split("\r\n").filter(|l| !l.is_empty());
        let mut out = format!("{}\r\nHost: {authority}\r\n", lines.next().unwrap_or_default());
        for line in lines.filter(|l| !l.to_ascii_lowercase().starts_with("host:")) {
            out.push_str(line);
            out.push_str("\r\n");
        }
        out.push_str("\r\n");
        self.raw = out.into_bytes();
        self.headers.retain(|(n, _)| !n.eq_ignore_ascii_case("host"));
        self.headers.insert(0, ("Host".into(), authority));
    }

    /// The request body's framing, refusing what could be read two ways (RFC 9112 6.1, 6.3): a
    /// `Transfer-Encoding` with a `Content-Length`, one whose last coding isn't chunked, or
    /// `Content-Length`s that disagree.
    fn body(&self) -> Option<Framing> {
        let lengths: Vec<&str> = self
            .headers
            .iter()
            .filter(|(n, _)| n.eq_ignore_ascii_case("content-length"))
            .flat_map(|(_, v)| v.split(','))
            .map(str::trim)
            .collect();
        if lengths.windows(2).any(|w| w[0] != w[1]) {
            return None;
        }
        let codings: Vec<String> = self
            .headers
            .iter()
            .filter(|(n, _)| n.eq_ignore_ascii_case("transfer-encoding"))
            .flat_map(|(_, v)| v.split(','))
            .map(|c| c.trim().to_ascii_lowercase())
            .filter(|c| !c.is_empty())
            .collect();
        if !codings.is_empty() && (!lengths.is_empty() || codings.last().map(String::as_str) != Some("chunked")) {
            return None;
        }
        framing(&self.headers, false).ok()
    }

    /// The head re-issued to the origin: origin form, proxy-only headers dropped, the rest as sent.
    fn forward(&self, path: &str) -> Vec<u8> {
        let text = String::from_utf8_lossy(&self.raw);
        let mut out = format!("{} {path} {}\r\n", self.method, self.version);
        for line in text.split("\r\n").skip(1).filter(|l| !l.is_empty()) {
            let lower = line.to_ascii_lowercase();
            if !lower.starts_with("proxy-connection:") && !lower.starts_with("proxy-authorization:") {
                out.push_str(line);
                out.push_str("\r\n");
            }
        }
        out.push_str("\r\n");
        out.into_bytes()
    }

    /// Whether the client means the connection to end after this request.
    fn closes(&self) -> bool {
        let tokens = header(&self.headers, "connection").unwrap_or_default().to_ascii_lowercase();
        let has = |t: &str| tokens.split(',').any(|x| x.trim() == t);
        has("close") || (self.version.eq_ignore_ascii_case("HTTP/1.0") && !has("keep-alive"))
    }
}

/// The most the reader takes from the client during one hold: past it, the client waits (its
/// bytes stay in the socket) and a client that goes away then is noticed when the hold ends.
const STASH_MAX: usize = 256 * 1024;

/// How often the reader, waiting for the client, looks whether its hold ended: it gives the
/// client's side back about this long after a release.
const READER_POLL: Duration = Duration::from_millis(50);

/// The client connection's reading side and what was read from it but not yet sent on.
struct Client {
    rd: TcpStream,
    buf: Vec<u8>,
    /// The client closed its side, or a read failed.
    eof: bool,
    /// The segment's breakpoint connection and its reader's stash, while it has one.
    side: Option<Side>,
}

/// A segment's breakpoint connection (#1835): its reader reads the client while a held request
/// keeps the client's direction from it, into `stash`.
struct Side {
    conn: Arc<breakpoint::Conn>,
    stash: Arc<Mutex<Stash>>,
    /// The reader's clone of the client's socket, until the relay starts the reader with it.
    rd: Option<TcpStream>,
}

/// A segment's breakpoint connection on `reg`, and its reader's [`Side`] when `rd`, the reader's
/// clone of the client's socket, could be made. Without one no reader starts, so the connection
/// takes no reader either: a hold then leaves the client's direction waiting for its release,
/// as before #1835, never for a reader that doesn't exist.
fn breakpoint_side(reg: Arc<breakpoint::Registry>, rd: std::io::Result<TcpStream>) -> (Arc<breakpoint::Conn>, Option<Side>) {
    let rd = rd.ok();
    let conn = breakpoint::Conn::new(reg, rd.is_some());
    let side = rd.map(|rd| Side { conn: conn.clone(), stash: Arc::default(), rd: Some(rd) });
    (conn, side)
}

/// What the reader took from the client while it had the client's side, for the requests after.
#[derive(Default)]
struct Stash {
    bytes: Vec<u8>,
    /// The client closed its side, or a read failed.
    eof: bool,
}

impl Stash {
    fn of(m: &Mutex<Stash>) -> MutexGuard<'_, Stash> {
        m.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// How reading a request head went.
enum Got {
    Head(Request),
    /// Closed between requests.
    Closed,
    /// Closed mid-head, or a read failed.
    Failed,
    /// A head past [`MAX_HEAD`]: answered 431.
    TooLarge,
    /// A head with no request line the proxy can read: answered 400.
    Bad,
}

impl Client {
    /// Reads more; false once the client closed or a read failed. What the reader took during a
    /// hold comes first: it was read after everything in `buf`.
    fn fill(&mut self) -> bool {
        if let Some(side) = &self.side {
            side.conn.wait_resumed();
            let mut st = Stash::of(&side.stash);
            self.eof |= st.eof;
            if !st.bytes.is_empty() {
                self.buf.append(&mut st.bytes);
                return true;
            }
        }
        if self.eof {
            return false;
        }
        let mut chunk = [0u8; 16 * 1024];
        match self.rd.read(&mut chunk) {
            Ok(0) | Err(_) => {
                self.eof = true;
                false
            }
            Ok(n) => {
                self.buf.extend_from_slice(&chunk[..n]);
                true
            }
        }
    }

    /// The segment is over: its connection ends, and what its reader took stays for the next.
    fn end_side(&mut self) {
        let Some(side) = self.side.take() else { return };
        side.conn.shut();
        let mut st = Stash::of(&side.stash);
        self.buf.append(&mut st.bytes);
        self.eof |= st.eof;
    }

    fn head(&mut self) -> Got {
        loop {
            // Blank lines before a request are allowed (RFC 9112 2.2).
            while self.buf.starts_with(b"\r\n") {
                self.buf.drain(..2);
            }
            if let Some(end) = self.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                if end + 4 > MAX_HEAD {
                    return Got::TooLarge;
                }
                let raw: Vec<u8> = self.buf.drain(..end + 4).collect();
                if !fields_well_formed(&raw) {
                    return Got::Bad;
                }
                let mut copy = raw.clone();
                let Ok(Some(head)) = take_head(&mut copy) else { return Got::Bad };
                let [method, target, rest @ ..] = head.first.as_slice() else { return Got::Bad };
                let version = rest.first().cloned().unwrap_or_else(|| "HTTP/1.1".into());
                let mut req = Request { method: method.clone(), target: target.clone(), version, headers: head.headers, raw };
                if !req.method.eq_ignore_ascii_case("CONNECT") {
                    req.fix_host();
                }
                return Got::Head(req);
            }
            if self.buf.len() > MAX_HEAD {
                return Got::TooLarge;
            }
            if !self.fill() {
                return if self.buf.is_empty() { Got::Closed } else { Got::Failed };
            }
        }
    }
}

/// Whether every header line of `raw` is `name: value` with a name of token characters and no
/// whitespace before the colon (RFC 9112 5.1: `Host :` or `Content-Length :` must be refused,
/// not read one way here and another way upstream), and none is folded onto the line before.
fn fields_well_formed(raw: &[u8]) -> bool {
    let text = String::from_utf8_lossy(raw);
    text.split("\r\n").skip(1).filter(|l| !l.is_empty()).all(|line| {
        line.split_once(':')
            .is_some_and(|(name, _)| !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)))
    })
}

/// Serves a connection whose first byte isn't SOCKS: `CONNECT` tunnels as before; plain requests
/// are routed one by one.
pub(crate) fn serve(s: &Shared, client: TcpStream, started: Instant) {
    let Ok(rd) = client.try_clone() else { return };
    let mut reader = Client { rd, buf: Vec::new(), eof: false, side: None };
    let mut req = match reader.head() {
        Got::Head(r) => r,
        Got::Closed | Got::Failed => return,
        Got::TooLarge => return refuse(&client, TOO_LARGE),
        Got::Bad => return refuse(&client, BAD_REQUEST),
    };
    let client_port = client.peer_addr().ok().map(|a| a.port());
    // In the table of open connections until the last segment's flows are logged (#650).
    let mut open = None;
    let mut started = started;
    loop {
        if req.method.eq_ignore_ascii_case("CONNECT") {
            drop(open);
            let (h, p) = split_host(&req.target, 443);
            return connect_and_tunnel(s, client, started, req.method, h, p, reader.buf);
        }
        let Some((host, port, path)) = req.origin() else { return refuse(&client, BAD_REQUEST) };
        let conn = open.get_or_insert_with(|| s.open_conn(client_port)).id;
        let seg = Segment { s, client: &client, client_port, conn, host, port };
        match seg.run(&mut reader, req, path, started) {
            Some(next) => {
                req = next;
                started = Instant::now();
            }
            None => return,
        }
    }
}

/// Answers the client with `reply` and closes the connection.
fn refuse(client: &TcpStream, reply: &[u8]) {
    let _ = (&*client).write_all(reply);
    let _ = client.shutdown(Shutdown::Both);
}

/// One upstream on a client connection.
struct Segment<'a> {
    s: &'a Shared,
    client: &'a TcpStream,
    client_port: Option<u16>,
    conn: u64,
    host: String,
    port: u16,
}

impl Segment<'_> {
    /// Applies the host's profile, dials it and relays requests to it until one names another
    /// origin (returned, its responses before it all relayed) or the connection ends (`None`).
    fn run(&self, reader: &mut Client, first: Request, path: String, started: Instant) -> Option<Request> {
        let s = self.s;
        let mut flow = Flow::connection(&first.method, &self.host, self.port);
        (flow.client_port, flow.conn) = (self.client_port, self.conn);
        let profile = s.profile().for_host(&self.host);
        let refused = profile.offline || (profile.loss_pct > 0 && (crate::proxy::fastrand_percent() < profile.loss_pct));
        if refused {
            // As `connect_and_tunnel` does: a lost connection stalls, then closes.
            flow.outcome = "refused".into();
            if !profile.offline {
                std::thread::sleep(Duration::from_secs(10));
            }
            let _ = self.client.shutdown(Shutdown::Both);
            flow.millis = started.elapsed().as_millis() as u64;
            s.record(flow);
            return None;
        }
        std::thread::sleep(Duration::from_millis(u64::from(profile.latency_ms)));
        let upstream = match dial(&self.host, self.port) {
            Ok(u) => u,
            Err(e) => {
                flow.outcome = format!("failed: {e}");
                let _ = (&*self.client).write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                flow.millis = started.elapsed().as_millis() as u64;
                s.record(flow);
                let _ = self.client.shutdown(Shutdown::Both);
                return None;
            }
        };
        let _relay = s.open_relay(&self.host, self.client, &upstream);
        let (limit, generation) = s.capture_limit();
        // Inspection on: each request is its own flow, until it goes off. Mock rules and
        // breakpoints (#708, #709) act on a request only while inspection watches it.
        let live = match limit {
            Some(_) => Some(s.live(generation, &[self.client, &upstream])?),
            None => None,
        };
        let watch = limit.map(|limit| {
            let w = H1::new("http", limit).with_budget(s.budget.clone());
            Watch::new(Box::new(w), &self.host, self.port, "plain", generation).with_origin(&flow)
        });
        // The segment's breakpoints say when the client goes away, so what they hold ends then;
        // a held request stops the client's direction reading, so a reader takes over meanwhile
        // (#1824, #1835).
        let mocking = (limit.is_some() && (!s.mocks.rules().is_empty() || !s.breakpoints.rules().is_empty())).then(|| {
            let (conn, side) = breakpoint_side(s.breakpoints.clone(), self.client.try_clone());
            reader.side = side;
            (conn.clone(), Mocking::new(Box::new(crate::mock_h1::MockH1::with_breakpoints(breakpoint::Source::Conn(conn)))))
        });
        let (conn, mocking) = mocking.unzip();
        let relay = Relay {
            s,
            host: &self.host,
            port: self.port,
            client: self.client,
            upstream: &upstream,
            watch: watch.as_ref(),
            mocking: mocking.as_ref(),
            conn,
            dev: Mutex::new(()),
            org: Mutex::new(()),
            state: Mutex::new(State {
                answers: H1::new("http", 0).without_frames(),
                gone: false,
                client_closed: false,
                writing: false,
                ending: false,
                asked_close: false,
                progress: Instant::now(),
            }),
            changed: Condvar::new(),
            last_up: AtomicBool::new(true),
        };
        let (next, up, down) = relay.run(reader, first, path);
        reader.end_side();
        drop(live);
        match &watch {
            None => {
                flow.bytes_up = up;
                flow.bytes_down = down;
                flow.millis = started.elapsed().as_millis() as u64;
                s.record(flow);
            }
            Some(w) => {
                if w.stale(s) {
                    // Ended by turning inspection off (or changing it): this connection is done.
                    return None;
                }
                if w.finish(s, Instant::now()) == 0 {
                    flow.bytes_up = up;
                    flow.bytes_down = down;
                    flow.millis = started.elapsed().as_millis() as u64;
                    flow.inspect = Some("plain".into());
                    flow.inspect_note = Some("no HTTP request was read on this connection".into());
                    s.record(flow);
                }
            }
        }
        next
    }
}

/// What both directions of a segment share.
struct State {
    /// Requests sent on and the responses relayed to the client: when none is waiting, the
    /// upstream can be changed.
    answers: H1,
    /// The upstream closed (or failed) on its own.
    gone: bool,
    /// The client's side was closed: nothing more goes to it.
    client_closed: bool,
    /// Bytes counted as a response are on their way to the client ([`Relay::to_device`]): the
    /// relay's answer waits for them, so nothing closes the client's side under them.
    writing: bool,
    /// The up direction is ending the segment: the down direction leaves the client alone.
    ending: bool,
    /// A request sent asked for the connection to close after it.
    asked_close: bool,
    /// When a request last went up or response bytes last reached the client.
    progress: Instant,
}

/// How waiting for the responses owed ended.
#[derive(PartialEq)]
enum Answers {
    /// Every one reached the client, which is still there.
    All,
    /// A `101` reached it: the rest of the connection is the upgraded protocol.
    Upgraded,
    /// The upstream went, the client did, the responses couldn't be read, or nothing reached
    /// the client for [`ANSWER_IDLE`].
    Failed,
}

/// Why the up direction stopped.
enum Up {
    /// A request for another origin, the responses before it all relayed.
    Next(Request),
    /// The client closed its side: the connection ends once what it is owed is relayed.
    Closed,
    /// The proxy ended the connection: the relay failed, or it refused a request.
    Ended,
}

impl Up {
    /// Why the holds of a connection that ended this way end (#1824): the client went away, or
    /// the proxy ended the connection under it.
    fn why(&self) -> Option<&'static str> {
        match self {
            Up::Next(_) => None,
            Up::Closed => Some(breakpoint::CLOSED),
            Up::Ended => Some(breakpoint::ENDED),
        }
    }
}

struct Relay<'a> {
    s: &'a Shared,
    host: &'a str,
    port: u16,
    client: &'a TcpStream,
    upstream: &'a TcpStream,
    watch: Option<&'a Watch>,
    mocking: Option<&'a Mocking>,
    /// The segment's breakpoint connection, when its breakpoints can hold.
    conn: Option<Arc<breakpoint::Conn>>,
    /// Held while writing to the client, and to the upstream (both directions may, mocking).
    dev: Mutex<()>,
    org: Mutex<()>,
    state: Mutex<State>,
    changed: Condvar,
    last_up: AtomicBool,
}

impl Relay<'_> {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Runs both directions; returns the next request (if the connection goes on to another
    /// origin) and the bytes moved up and down.
    fn run(&self, reader: &mut Client, first: Request, path: String) -> (Option<Request>, u64, u64) {
        let _ = self.client.set_nodelay(true);
        let _ = self.upstream.set_nodelay(true);
        let side = reader.side.as_mut().and_then(|s| Some((s.conn.clone(), s.stash.clone(), s.rd.take()?)));
        let (side, reader_rd) = match side {
            Some((conn, stash, rd)) => (Some((conn, stash)), Some(rd)),
            None => (None, None),
        };
        std::thread::scope(|scope| {
            if let (Some((conn, stash)), Some(rd)) = (&side, reader_rd) {
                scope.spawn(move || take_over(conn, stash, rd));
            }
            let up = scope.spawn(|| {
                let (how, total) = self.up(reader, first, path);
                // The client is done with the connection: what it holds ends (#1824).
                if let (Some(why), Some(conn)) = (how.why(), &self.conn) {
                    if let Some(w) = self.watch {
                        self.mark_held(w);
                    }
                    conn.closed(why);
                }
                (how, total)
            });
            let down = self.down();
            let (next, up) = up.join().unwrap_or((Up::Ended, 0));
            // Both directions are done: the reader ends with the segment's connection.
            if let Some((conn, _)) = &side {
                conn.shut();
            }
            (
                match next {
                    Up::Next(r) => Some(r),
                    Up::Closed | Up::Ended => None,
                },
                up,
                down,
            )
        })
    }

    /// Writes to the client and counts the responses that ended; false once it can't.
    fn to_device(&self, b: &[u8]) -> bool {
        // Held from the count to the write, so bytes reach the client in the order counted and
        // the up direction's own replies (`reply`) wait for them.
        let _w = self.dev.lock().unwrap_or_else(|p| p.into_inner());
        let mut st = self.state();
        if st.ending || st.client_closed {
            // The segment is over: whatever the origin sends now answers nothing the client asked.
            return false;
        }
        let now = Instant::now();
        st.progress = now;
        let before = st.answers.fed();
        let was_upgraded = st.answers.upgraded();
        st.answers.server(b, now);
        let upgraded = was_upgraded || st.answers.upgraded();
        // Only bytes inside a response owed go to the client: the origin's bytes past its last
        // owed response (a forged response for the next origin's request) never do.
        let placed = if upgraded {
            b.len()
        } else if st.answers.stopped() && st.answers.waiting() > 0 {
            // An owed response that can't be read: none of it is placed.
            0
        } else {
            usize::try_from(st.answers.owed().saturating_sub(before)).unwrap_or(usize::MAX).min(b.len())
        };
        let refused = placed < b.len();
        if refused {
            // Responses that can't be read (bytes no request asked for, a bad length or status
            // line, too many pipelined): which request a later byte answers is unknown, so
            // nothing more is routed on this connection.
            st.client_closed = true;
        }
        // Counted above, but still on their way to the client until the write below: `answers`
        // waits for that, so nothing closes the client's side under the bytes.
        st.writing = true;
        drop(st);
        let ok = (&*self.client).write_all(&b[..placed]).is_ok();
        self.state().writing = false;
        self.changed.notify_all();
        if refused {
            let _ = self.client.shutdown(Shutdown::Both);
            let _ = self.upstream.shutdown(Shutdown::Both);
        }
        ok && !refused
    }

    /// A reply of the proxy's own (`400`, `431`), written after what the client is owed.
    fn reply(&self, b: &[u8]) {
        let _w = self.dev.lock().unwrap_or_else(|p| p.into_inner());
        if !self.state().client_closed {
            let _ = (&*self.client).write_all(b);
        }
    }

    fn to_origin(&self, b: &[u8]) -> bool {
        let _w = self.org.lock().unwrap_or_else(|p| p.into_inner());
        (&*self.upstream).write_all(b).is_ok()
    }

    /// Sends client bytes on: `seen` as the client sent them (the watcher's), `out` as the
    /// origin gets them. False once the relay can't go on.
    fn send(&self, seen: &[u8], out: &[u8]) -> bool {
        let s = self.s;
        if let Some(w) = self.watch {
            self.mark_held(w);
            w.feed(s, true, seen, Instant::now());
        }
        turnaround(s, self.host, true, &self.last_up);
        match self.mocking {
            Some(m) => m.up(s, self.host, self.watch, out, &|b| self.to_device(b), &|b| self.to_origin(b), &|_| {}),
            None => {
                s.pace(out.len(), true, self.host);
                self.to_origin(out)
            }
        }
    }

    /// Marks the flows of holds the segment opened that are still undecided, before the watcher
    /// sees more of the client's bytes: a flow that ends while held says so.
    fn mark_held(&self, w: &Watch) {
        if let Some(conn) = &self.conn {
            conn.mark_opened(|key, note| w.mark(key, crate::capture::Mark::Held(note)));
        }
    }

    /// Ends both sides: the relay failed.
    fn fail(&self) -> Up {
        let mut st = self.state();
        st.ending = true;
        st.client_closed = true;
        // Bytes counted as owed may still be on their way to the client (`to_device` writes after
        // counting): closing now would cut them off, so the client would see a close, not the
        // response it is owed. The origin's direction writes at once; the wait is bounded anyway.
        while st.writing {
            let Some(left) = (st.progress + ANSWER_IDLE).checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else { break };
            st = self.changed.wait_timeout(st, left).unwrap_or_else(|p| p.into_inner()).0;
        }
        drop(st);
        let _ = self.upstream.shutdown(Shutdown::Both);
        let _ = self.client.shutdown(Shutdown::Both);
        Up::Ended
    }

    /// Waits until every request sent has its response relayed (written to the client, too), the
    /// upstream went away, the counter stopped, or nothing reached the client for [`ANSWER_IDLE`].
    fn answers(&self) -> Answers {
        let mut st = self.state();
        while st.writing || (st.answers.waiting() > 0 && !st.gone && !st.answers.stopped() && !st.client_closed) {
            let Some(left) = (st.progress + ANSWER_IDLE).checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else {
                return Answers::Failed;
            };
            st = self.changed.wait_timeout(st, left).unwrap_or_else(|p| p.into_inner()).0;
        }
        if st.client_closed {
            Answers::Failed
        } else if st.answers.upgraded() {
            Answers::Upgraded
        } else if st.answers.waiting() == 0 && st.answers.idle() && !st.answers.stopped() {
            Answers::All
        } else {
            Answers::Failed
        }
    }

    /// The client closed its side: the upstream's write side closes, and once the responses are
    /// relayed, the rest of the segment.
    fn client_closed(&self) -> Up {
        let _ = self.upstream.shutdown(Shutdown::Write);
        match self.answers() {
            Answers::All => {
                self.state().ending = true;
                let _ = self.client.shutdown(Shutdown::Write);
                let _ = self.upstream.shutdown(Shutdown::Both);
            }
            // The upgraded protocol goes on until the upstream closes.
            Answers::Upgraded => {}
            Answers::Failed => {
                self.fail();
            }
        }
        Up::Closed
    }

    /// Answers the client with `reply` once the responses it is owed are in, and ends both sides.
    fn refuse(&self, reply: &[u8]) -> Up {
        if self.answers() == Answers::All {
            self.reply(reply);
        }
        self.fail()
    }

    /// Sends everything the client sends to this upstream unread, until it closes.
    fn raw(&self, reader: &mut Client, total: &mut u64) -> Up {
        loop {
            let chunk = std::mem::take(&mut reader.buf);
            if !chunk.is_empty() {
                if !self.send(&chunk, &chunk) {
                    return self.fail();
                }
                *total += chunk.len() as u64;
            }
            if !reader.fill() {
                let _ = self.upstream.shutdown(Shutdown::Write);
                return Up::Closed;
            }
        }
    }

    /// The client's direction: requests for this origin go on, in origin form.
    fn up(&self, reader: &mut Client, mut req: Request, mut path: String) -> (Up, u64) {
        let mut total = 0u64;
        loop {
            let Some(mut body) = req.body() else { return (self.refuse(BAD_REQUEST), total) };
            let upgrade = header(&req.headers, "upgrade").is_some();
            {
                let mut st = self.state();
                let now = Instant::now();
                st.progress = now;
                st.answers.client(&req.raw, now);
                st.asked_close |= req.closes();
            }
            let head = req.forward(&path);
            if !self.send(&req.raw, &head) {
                return (self.fail(), total);
            }
            total += head.len() as u64;
            while !matches!(body, Framing::None) {
                if reader.buf.is_empty() && !reader.fill() {
                    return (self.client_closed(), total);
                }
                let mut payload = Vec::new();
                let Ok((used, done)) = body_step(&mut body, &reader.buf, &mut payload) else { return (self.fail(), total) };
                let chunk: Vec<u8> = reader.buf.drain(..used).collect();
                self.state().answers.client(&chunk, Instant::now());
                if !chunk.is_empty() && !self.send(&chunk, &chunk) {
                    return (self.fail(), total);
                }
                total += used as u64;
                if done {
                    break;
                }
            }
            if upgrade {
                // Only a `101` that reached the client makes the rest another protocol; a refusal
                // (`200` to `Upgrade: h2c`, a `403` or `426` to a WebSocket) leaves it HTTP.
                match self.answers() {
                    Answers::All => {}
                    Answers::Upgraded => return (self.raw(reader, &mut total), total),
                    Answers::Failed => return (self.fail(), total),
                }
            }
            let next = match reader.head() {
                Got::Head(r) => r,
                Got::Closed | Got::Failed => return (self.client_closed(), total),
                Got::TooLarge => return (self.refuse(TOO_LARGE), total),
                Got::Bad => return (self.refuse(BAD_REQUEST), total),
            };
            if self.state().answers.stopped() {
                return (self.fail(), total);
            }
            let same = next.origin().filter(|(h, p, _)| h.eq_ignore_ascii_case(self.host) && *p == self.port);
            let gone = self.state().gone;
            if let (Some((_, _, p)), false) = (&same, gone) {
                path.clone_from(p);
                req = next;
                continue;
            }
            // Another origin (or this one again after it closed): the responses come first.
            if self.answers() != Answers::All {
                return (self.fail(), total);
            }
            self.state().ending = true;
            let _ = self.upstream.shutdown(Shutdown::Both);
            return (Up::Next(next), total);
        }
    }

    /// The origin's direction, until it closes or the up direction ends the segment.
    fn down(&self) -> u64 {
        let s = self.s;
        let Ok(mut rd) = self.upstream.try_clone() else { return 0 };
        let mut buf = vec![0u8; crate::proxy::RELAY_MIN];
        let mut total = 0u64;
        let mut go = true;
        loop {
            let n = match rd.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            turnaround(s, self.host, false, &self.last_up);
            total += n as u64;
            match self.mocking {
                Some(m) => {
                    go = m.down(s, self.host, self.watch, &buf[..n], &|b| self.to_device(b), &|b| self.to_origin(b), &|_| {});
                    if !go {
                        break;
                    }
                }
                None => {
                    if let Some(w) = self.watch {
                        w.feed(s, false, &buf[..n], Instant::now());
                    }
                    let kbps = s.profile().rate_kbps(self.host, false);
                    s.pace_at(n, false, kbps);
                    if !self.to_device(&buf[..n]) {
                        go = false;
                        break;
                    }
                    buf.resize(crate::proxy::relay_size(buf.len(), n, kbps), 0);
                }
            }
        }
        if go && let Some(m) = self.mocking {
            m.settle();
        }
        let mut st = self.state();
        if !st.ending {
            st.gone = true;
            if !go {
                st.client_closed = true;
                let _ = self.client.shutdown(Shutdown::Both);
                let _ = self.upstream.shutdown(Shutdown::Both);
            } else if st.answers.waiting() > 0 || st.answers.stopped() || st.asked_close {
                // A response cut short, one that ends with the connection, or a client that
                // asked to close: it sees the close.
                st.client_closed = true;
                let _ = self.client.shutdown(Shutdown::Write);
            }
            // Otherwise every response is in and the client may send another request: it goes
            // to a new upstream.
        }
        drop(st);
        self.changed.notify_all();
        total
    }
}

/// Reads the client while a held request keeps the client's direction from it (it waits for its
/// holds in its own thread), so a client that closes meanwhile ends the hold at once (#1835).
/// What it reads goes into the stash, in order, for the requests after; the client's direction
/// waits for the reader to give the side back before it reads again, so one reads at a time.
fn take_over(conn: &breakpoint::Conn, stash: &Mutex<Stash>, mut rd: TcpStream) {
    let mut buf = vec![0u8; 16 * 1024];
    while let Some(hold) = conn.next_stalled() {
        // The client's direction reads nothing while the reader has its side, so the timeout,
        // which the socket's clones share, is the reader's alone until it gives the side back.
        let _ = rd.set_read_timeout(Some(READER_POLL));
        // A hold that ended before the reader took it (the next pipelined request was held and
        // let go meanwhile) goes straight back.
        while !hold.ended() {
            match rd.read(&mut buf) {
                Ok(0) => {
                    gone(conn, stash);
                    break;
                }
                Ok(n) => {
                    let mut st = Stash::of(stash);
                    st.bytes.extend_from_slice(&buf[..n]);
                    if st.bytes.len() >= STASH_MAX {
                        break;
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted
                    ) => {}
                Err(_) => {
                    gone(conn, stash);
                    break;
                }
            }
        }
        let _ = rd.set_read_timeout(None);
        conn.resumed();
    }
}

/// The client went away while the reader had its side: what the segment holds ends now.
fn gone(conn: &breakpoint::Conn, stash: &Mutex<Stash>) {
    Stash::of(stash).eof = true;
    conn.closed(breakpoint::CLOSED);
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;

    /// #1835: a segment whose client socket can't be cloned for a reader gets a breakpoint
    /// connection that takes no reader, so a hold never makes `fill` wait for one that doesn't
    /// exist; one that can gets both.
    #[test]
    fn a_reader_only_with_a_socket_to_read() {
        let reg = Arc::new(breakpoint::Registry::default());
        let (conn, side) = breakpoint_side(reg.clone(), Err(std::io::Error::other("no clone")));
        assert!(side.is_none());
        assert!(!conn.takes_reader());

        let l = TcpListener::bind("127.0.0.1:0").expect("bind");
        let c = TcpStream::connect(l.local_addr().expect("addr")).expect("connect");
        let (conn, side) = breakpoint_side(reg, c.try_clone());
        assert!(side.is_some_and(|s| s.rd.is_some()));
        assert!(conn.takes_reader());
    }
}
