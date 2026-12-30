//! The SDK channel's host end (#3323, docs/design/sdk-channel.md): the thread that owns each
//! accepted stream, runs `sim_core::sdk_channel::conn`'s state machine over it, and keeps the
//! per-bundle event logs (`sim_core::sdk_channel::ring`).
//!
//! It takes any accepted stream (a Unix socket or loopback TCP); what a stream's endpoint is (emu's
//! `<avd>/simee/sdk.sock`, an `adb reverse` port, a loopback port) and the channel file on the
//! device are the callers' (#2479, #2480). `sdk_events` (#2481) reads [`SdkHost::events`] and
//! `sdk_request` (#2482) calls [`SdkHost::request`]. On Windows the Unix-socket listener answers
//! `Unsupported` through `sim_core::net`.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::Value;
use sim_a11y::screen::SdkRoute;
use sim_core::net::{UnixListener, UnixStream};
use sim_core::sdk_channel::conn::{Action, Armed, Conn};
use sim_core::sdk_channel::ring::{self, Ring};
use sim_core::sdk_channel::{AckResult, Event, RequestKind, ResError, Split, Typed, split_line};

/// The hosts of this process, by device id: `sdk_events` finds a device's channel here.
static HOSTS: LazyLock<Mutex<HashMap<String, SdkHost>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// How long a connection thread waits on its socket before looking at time and commands.
const POLL: Duration = Duration::from_millis(20);

/// What a request came back as: the app's `body`, or why not.
pub type Outcome = Result<Option<Value>, ResError>;

/// A connected byte stream the host can read on one handle and write on another.
pub trait Stream: Read + Write + Send + Sized + 'static {
    fn duplicate(&self) -> io::Result<Self>;
    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()>;
}

impl Stream for UnixStream {
    fn duplicate(&self) -> io::Result<Self> {
        self.try_clone()
    }

    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        UnixStream::set_read_timeout(self, timeout)
    }
}

impl Stream for TcpStream {
    fn duplicate(&self) -> io::Result<Self> {
        self.try_clone()
    }

    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        TcpStream::set_read_timeout(self, timeout)
    }
}

struct Request {
    id: u64,
    kind: RequestKind,
    payload: Value,
    deadline_ms: u64,
    reply: Sender<Outcome>,
}

struct ConnEntry {
    bundle: String,
    process: String,
    pid: u32,
    capabilities: Value,
    requests: Sender<Request>,
}

#[derive(Default)]
struct State {
    armed: Vec<Armed>,
    logs: HashMap<String, Ring>,
    conns: HashMap<u64, ConnEntry>,
    /// The last route each app reported.
    routes: HashMap<String, Reported>,
    /// Counts what a waiting reader cares about: a batch stored, a connection coming or going.
    changes: u64,
    /// The stamp the next stored batch gets, across every bundle's log.
    arrivals: u64,
}

/// A route, the process that reported it and when, on the device's clock.
struct Reported {
    pid: u32,
    at: i64,
    route: SdkRoute,
}

struct Inner {
    device: String,
    /// Names this host's logs: a cursor from another host (a restarted one) is refused.
    generation: String,
    /// The size caps of each bundle's log.
    limits: (usize, usize),
    changed: Condvar,
    clock: Clock,
    next_conn: AtomicU64,
    next_request: AtomicU64,
    state: Mutex<State>,
}

/// Where the host reads time from: the real clock, or a test's, advanced by hand.
enum Clock {
    Real(Instant),
    #[cfg(all(unix, any(test, feature = "testing")))]
    Manual(Arc<AtomicU64>),
}

/// One device's channel: its armed apps, their event logs and live connections.
#[derive(Clone)]
pub struct SdkHost {
    inner: Arc<Inner>,
}

/// The apps connected right now, for `sdk_request` to pick a process from.
#[derive(Debug, Clone, PartialEq)]
pub struct Connected {
    pub bundle_id: String,
    pub process: String,
    pub capabilities: Value,
}

impl SdkHost {
    pub fn new(device: &str) -> Self {
        Self::with_limits(device, ring::MAX_EVENTS, ring::MAX_BYTES)
    }

    /// A host whose logs keep at most `max_events` events or `max_bytes` of encoded JSON each.
    pub fn with_limits(device: &str, max_events: usize, max_bytes: usize) -> Self {
        Self::with_clock(device, max_events, max_bytes, Clock::Real(Instant::now()))
    }

    /// A host whose time is `millis`, which a test advances: every deadline is measured on it.
    #[cfg(all(unix, any(test, feature = "testing")))]
    pub fn with_manual_clock(device: &str, millis: Arc<AtomicU64>) -> Self {
        Self::with_clock(device, ring::MAX_EVENTS, ring::MAX_BYTES, Clock::Manual(millis))
    }

    fn with_clock(device: &str, max_events: usize, max_bytes: usize, clock: Clock) -> Self {
        let inner = Inner {
            device: device.to_owned(),
            generation: sim_core::entropy::hex(8).unwrap_or_else(|_| format!("{:x}", std::process::id())),
            limits: (max_events, max_bytes),
            changed: Condvar::new(),
            clock,
            next_conn: AtomicU64::new(1),
            next_request: AtomicU64::new(1),
            state: Mutex::new(State::default()),
        };
        Self { inner: Arc::new(inner) }
    }

    /// The host of `device` in this process, if one was installed with [`install`](Self::install).
    pub fn of(device: &str) -> Option<Self> {
        HOSTS.lock().unwrap_or_else(|e| e.into_inner()).get(device).cloned()
    }

    /// Make this the host `sdk_events` reads for `device` (replacing any other).
    pub fn install(&self, device: &str) {
        HOSTS.lock().unwrap_or_else(|e| e.into_inner()).insert(device.to_owned(), self.clone());
    }

    /// Whether `bundle_id` (any bundle when `None`) has a live connection.
    pub fn is_connected(&self, bundle_id: Option<&str>) -> bool {
        self.state().conns.values().any(|c| bundle_id.is_none_or(|b| c.bundle == b))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Arm `bundle_id`: a fresh token (32 random bytes as hex) for its channel file. Arming again
    /// replaces the token; connections already welcomed stay.
    pub fn arm(&self, bundle_id: &str) -> io::Result<String> {
        let token = sim_core::entropy::hex(32)?;
        let mut state = self.state();
        state.armed.retain(|a| a.bundle_id != bundle_id);
        state.armed.push(Armed { bundle_id: bundle_id.to_owned(), token: token.clone() });
        state.logs.entry(bundle_id.to_owned()).or_insert_with(|| Ring::new(self.inner.limits.0, self.inner.limits.1));
        Ok(token)
    }

    /// Take back `bundle_id`'s token: a `hello` carrying it is refused from now on. Its log and
    /// the connections already welcomed stay.
    pub fn disarm(&self, bundle_id: &str) {
        self.state().armed.retain(|a| a.bundle_id != bundle_id);
    }

    /// Events of `bundle_id` from `cursor` (0 for the oldest kept); `None` if it was never armed.
    pub fn events(&self, bundle_id: &str, cursor: u64, limit: usize) -> Option<ring::Read> {
        self.state().logs.get(bundle_id).map(|r| r.read(cursor, limit))
    }

    /// The log's generation, which every cursor of `sdk_events` carries.
    pub fn generation(&self) -> &str {
        &self.inner.generation
    }

    /// The bundles that have a log (armed, or heard from), sorted.
    pub fn bundles(&self) -> Vec<String> {
        let mut bundles: Vec<String> = self.state().logs.keys().cloned().collect();
        bundles.sort();
        bundles
    }

    /// How many changes (a batch stored, a connection coming or going) have happened; pass it to
    /// [`SdkHost::wait_change`].
    pub fn changes(&self) -> u64 {
        self.state().changes
    }

    /// Wait until the change count is no longer `seen`, or `timeout` is over. Returns at once if
    /// a change happened since `seen` was read, so a change between a read and this call is never missed.
    pub fn wait_change(&self, seen: u64, timeout: Duration) {
        let state = self.state();
        let _ = self.inner.changed.wait_timeout_while(state, timeout, |s| s.changes == seen);
    }

    fn changed(&self, state: &mut State) {
        state.changes += 1;
        self.inner.changed.notify_all();
    }

    /// The cursor the next event of `bundle_id` gets, for a reader that wants only what follows.
    pub fn cursor(&self, bundle_id: &str) -> Option<u64> {
        self.state().logs.get(bundle_id).map(Ring::cursor)
    }

    /// The newest connection of `bundle_id` (the one named by `process`, when given): the one
    /// `request` sends to, so an app that restarted answers from its new process.
    pub fn newest(&self, bundle_id: &str, process: Option<&str>) -> Option<Connected> {
        let state = self.state();
        let (_, c) = state
            .conns
            .iter()
            .filter(|(_, c)| c.bundle == bundle_id && process.is_none_or(|p| c.process == p))
            .max_by_key(|(id, _)| **id)?;
        Some(Connected { bundle_id: c.bundle.clone(), process: c.process.clone(), capabilities: c.capabilities.clone() })
    }

    /// The route `bundle_id` last reported (a `navigation` event), while the process that reported it
    /// is connected: an app that restarted is on another screen until it says which.
    pub fn route(&self, bundle_id: &str) -> Option<SdkRoute> {
        let state = self.state();
        let last = state.routes.get(bundle_id)?;
        state.conns.values().any(|c| c.bundle == bundle_id && c.pid == last.pid).then(|| last.route.clone())
    }

    /// The live connections.
    pub fn connected(&self) -> Vec<Connected> {
        let state = self.state();
        let mut ids: Vec<&u64> = state.conns.keys().collect();
        ids.sort();
        ids.into_iter()
            .map(|id| {
                let c = &state.conns[id];
                Connected { bundle_id: c.bundle.clone(), process: c.process.clone(), capabilities: c.capabilities.clone() }
            })
            .collect()
    }

    /// Send the newest connection of `bundle_id` (the one named by `process`, when given) a
    /// request. The receiver gets one [`Outcome`]: the app's answer, `busy`, `timeout` at the
    /// deadline, or `failed` if the connection closes first.
    pub fn request(
        &self,
        bundle_id: &str,
        process: Option<&str>,
        kind: &str,
        payload: Value,
        deadline_ms: u64,
    ) -> Result<Receiver<Outcome>, String> {
        let kind = RequestKind::parse(kind).map_err(|e| e.to_string())?;
        kind.validate(&payload).map_err(|e| e.to_string())?;
        let (reply, answer) = mpsc::channel();
        let state = self.state();
        let target = state
            .conns
            .iter()
            .filter(|(_, c)| c.bundle == bundle_id && process.is_none_or(|p| c.process == p))
            .max_by_key(|(id, _)| **id)
            .map(|(_, c)| c.requests.clone())
            .ok_or_else(|| format!("`{bundle_id}` has no connection to the SDK channel"))?;
        drop(state);
        let id = self.inner.next_request.fetch_add(1, Ordering::Relaxed);
        target.send(Request { id, kind, payload, deadline_ms, reply }).map_err(|_| "the connection just closed".to_owned())?;
        Ok(answer)
    }

    /// Run the protocol over `stream` on a thread of its own, until either end closes.
    pub fn serve<S: Stream>(&self, stream: S) -> io::Result<JoinHandle<()>> {
        let reader = stream.duplicate()?;
        reader.set_read_timeout(Some(POLL))?;
        let host = self.clone();
        std::thread::Builder::new().name("sdk-channel".into()).spawn(move || host.run(reader, stream))
    }

    /// Listen on a Unix socket at `path`, serving each connection. Answers `Unsupported` where
    /// the host has no Unix sockets (Windows).
    pub fn listen_unix(&self, path: &Path) -> io::Result<Listener> {
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        let stop = Arc::new(AtomicBool::new(false));
        let (host, flag) = (self.clone(), stop.clone());
        let accept = std::thread::Builder::new().name("sdk-accept".into()).spawn(move || {
            for stream in listener.incoming() {
                if flag.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(stream) = stream {
                    // A failed spawn drops this one connection; the SDK reconnects.
                    let _ = host.serve(stream);
                }
            }
        })?;
        Ok(Listener { path: path.to_owned(), stop, accept: Some(accept) })
    }

    fn now(&self) -> Duration {
        match &self.inner.clock {
            Clock::Real(start) => start.elapsed(),
            #[cfg(all(unix, any(test, feature = "testing")))]
            Clock::Manual(millis) => Duration::from_millis(millis.load(Ordering::SeqCst)),
        }
    }

    fn run<S: Stream>(&self, mut reader: S, mut writer: S) {
        let id = self.inner.next_conn.fetch_add(1, Ordering::Relaxed);
        let armed = self.state().armed.clone();
        let mut conn = Conn::new(self.now(), &self.inner.device, armed);
        let (requests, inbox) = mpsc::channel::<Request>();
        let mut session = Session { host: self, id, requests: Some(requests), bundle: None, pending: HashMap::new() };
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = vec![0u8; 16 * 1024];
        'conn: loop {
            let mut todo = VecDeque::new();
            while let Ok(r) = inbox.try_recv() {
                match conn.request(self.now(), r.id, &r.kind, r.payload, r.deadline_ms) {
                    Ok(actions) => {
                        session.pending.insert(r.id, r.reply);
                        todo.extend(actions);
                    }
                    Err(e) => {
                        let _ = r.reply.send(Err(ResError { code: "invalid_payload".into(), message: e.to_string() }));
                    }
                }
            }
            if session.apply(&mut conn, &mut writer, todo) {
                break;
            }
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted) => {}
                Err(_) => break,
            }
            loop {
                let (line, used) = match split_line(&buf) {
                    Split::Line(line, rest) => (line.to_vec(), buf.len() - rest.len()),
                    Split::Incomplete => break,
                    // Too long: the state machine says `bye` and closes.
                    Split::TooLong(_) => (std::mem::take(&mut buf), 0),
                };
                buf.drain(..used);
                let actions = conn.on_line(self.now(), &line);
                if session.apply(&mut conn, &mut writer, actions.into()) {
                    break 'conn;
                }
            }
            let actions = conn.on_tick(self.now());
            if session.apply(&mut conn, &mut writer, actions.into()) {
                break;
            }
        }
        drop(session);
        let _ = writer.flush();
    }
}

/// The route a `navigation` event names, and when it was.
fn route_of(event: &Event) -> Option<(i64, SdkRoute)> {
    let Event::Typed(typed) = event else { return None };
    let Typed::Navigation { timestamp, destination, arguments, metadata, .. } = &**typed else { return None };
    let route = || SdkRoute {
        destination: destination.clone(),
        arguments: arguments.clone().unwrap_or_default(),
        metadata: metadata.clone().unwrap_or_default(),
    };
    (!destination.trim().is_empty()).then(|| (*timestamp, route()))
}

/// One connection's bookkeeping while it runs; leaving the registry on drop.
struct Session<'a> {
    host: &'a SdkHost,
    id: u64,
    requests: Option<Sender<Request>>,
    bundle: Option<String>,
    pending: HashMap<u64, Sender<Outcome>>,
}

impl Session<'_> {
    /// Do what `todo` says (and what doing it leads to). Whether the connection is over.
    fn apply<S: Write>(&mut self, conn: &mut Conn, writer: &mut S, mut todo: VecDeque<Action>) -> bool {
        let mut over = false;
        while let Some(action) = todo.pop_front() {
            match action {
                Action::Send(message) => {
                    let line = sim_core::sdk_channel::Message::Known(message).encode_line();
                    if writer.write_all(line.as_bytes()).and_then(|()| writer.flush()).is_err() {
                        over = true;
                    }
                }
                Action::Welcomed(hello) => {
                    self.bundle = Some(hello.bundle_id.clone());
                    if let Some(requests) = self.requests.take() {
                        let entry = ConnEntry {
                            bundle: hello.bundle_id.clone(),
                            process: hello.process.clone(),
                            pid: hello.pid,
                            capabilities: hello.capabilities.clone(),
                            requests,
                        };
                        let mut state = self.host.state();
                        state.conns.insert(self.id, entry);
                        self.host.changed(&mut state);
                    }
                }
                Action::Capabilities(capabilities) => {
                    if let Some(entry) = self.host.state().conns.get_mut(&self.id) {
                        entry.capabilities = capabilities;
                    }
                }
                Action::Store { id, events, .. } => {
                    let result = match &self.bundle {
                        Some(bundle) => {
                            let mut state = self.host.state();
                            let limits = self.host.inner.limits;
                            let stamp = state.arrivals;
                            state.arrivals += 1;
                            let route = events.iter().filter_map(route_of).max_by_key(|(at, _)| *at);
                            let pid = state.conns.get(&self.id).map(|c| c.pid);
                            match state
                                .logs
                                .entry(bundle.clone())
                                .or_insert_with(|| Ring::new(limits.0, limits.1))
                                .push_batch_at(events, stamp)
                            {
                                Ok(()) => {
                                    // Batches come out of order (an urgent one first, a refused one again), and a new
                                    // process sends what the last one left on disk.
                                    if let Some((pid, (at, route))) = pid.zip(route)
                                        && state.routes.get(bundle).is_none_or(|last| at >= last.at)
                                    {
                                        state.routes.insert(bundle.clone(), Reported { pid, at, route });
                                    }
                                    self.host.changed(&mut state);
                                    AckResult::Accepted
                                }
                                Err(ring::QueueFull) => AckResult::QueueFull,
                            }
                        }
                        None => AckResult::Invalid,
                    };
                    todo.extend(conn.stored(&id, result));
                }
                Action::Response { id, outcome } => {
                    if let Some(reply) = self.pending.remove(&id) {
                        let _ = reply.send(outcome);
                    }
                }
                Action::Close(_) => over = true,
            }
        }
        over
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        let mut state = self.host.state();
        if state.conns.remove(&self.id).is_some() {
            self.host.changed(&mut state);
        }
    }
}

/// A listening Unix socket; dropping it stops accepting and removes the socket file.
pub struct Listener {
    path: PathBuf,
    stop: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
}

impl Listener {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // `accept` blocks: one connection wakes it to see the flag.
        let _ = UnixStream::connect(&self.path);
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(all(test, unix))]
mod tests;
