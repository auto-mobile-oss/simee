//! What a `prototype` call talks to on a device: CtrlProxy's WebSocket on Android, the prototype
//! agent's loopback socket in an app on an iOS simulator (#2529). Both speak the same requests,
//! replies and pushed events; [`Link`] is one connection to either.
//!
//! The agent takes newline-delimited JSON, its first line a `hello` with the launch's token
//! (`sim_core::prototype_agent`). It dismisses what it shows when its last connection closes, as
//! CtrlProxy does, so the connection is kept between calls.
//!
//! An app stamped from a prototype has the same agent. Where this host runs it as a process of its own (host ART,
//! #5769), the lines go over a socket the process was started with: it has no network, and what it writes is not
//! trusted. The program around the app adds lines of its own, of the type `host`: that the app started or failed, and
//! what the screen shows once a change has come to rest (`crates/emu-hostart/app/src/Live.kt`).

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, channel, sync_channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_android::ctrlproxy::{Client, Error as CtrlError, Reply};
use sim_core::ctrlproxy::{Incoming, Request};
use sim_core::prototype_agent as agent;
use sim_prototype::revisions::Platform as ShownOn;

/// How many unclaimed push events are kept; older ones are dropped first.
const EVENT_BACKLOG: usize = 256;
/// The longest line read from the agent (its own limit for a frame it takes).
const MAX_LINE: usize = 64 << 20;
/// The longest line read from an app on host ART (`StreamConnection.MAX_FRAME_BYTES`, its own limit for a frame it takes).
const MAX_APP_LINE: usize = 16 << 20;
/// The most bytes of such an app that wait for a call to read them. Its agent gives up on a host that takes nothing for
/// 5 s, so they are read as they come; an app that says more than this between two calls is cut off.
const MAX_UNREAD: usize = 32 << 20;
/// What the agent calls the request CtrlProxy knows as [`INSPECT`]: one app shows one prototype.
const AGENT_STATUS: &str = "get_prototype_status";
const INSPECT: &str = "inspect_prototypes";

/// Why a request got no answer.
#[derive(Debug)]
pub(super) enum LinkError {
    /// The connection is gone; the request may have run.
    Dead(String),
    /// The connection still works.
    Failed(String),
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (LinkError::Dead(why) | LinkError::Failed(why)) = self;
        f.write_str(why)
    }
}

impl From<CtrlError> for LinkError {
    fn from(e: CtrlError) -> LinkError {
        match e {
            CtrlError::Closed(_) | CtrlError::Io(_) => LinkError::Dead(e.to_string()),
            e => LinkError::Failed(e.to_string()),
        }
    }
}

/// A connection to what shows prototypes on one device.
pub(crate) enum Link {
    CtrlProxy(Box<Client>),
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Agent(Box<Agent>),
}

impl From<Client> for Link {
    fn from(client: Client) -> Link {
        Link::CtrlProxy(Box::new(client))
    }
}

impl Link {
    /// Who answers, for an error.
    pub(super) fn name(&self) -> &'static str {
        match self {
            Link::CtrlProxy(_) => "CtrlProxy",
            Link::Agent(a) => a.home.name(),
        }
    }

    /// Which path a call took, as its answer says it.
    pub(super) fn via(&self) -> &'static str {
        match self {
            Link::CtrlProxy(_) => "ctrlproxy",
            Link::Agent(a) if matches!(a.home, Home::Simulator) => "prototype_agent",
            Link::Agent(_) => "host_art",
        }
    }

    pub(super) fn shown_on(&self) -> ShownOn {
        match self {
            Link::CtrlProxy(_) => ShownOn::Android,
            Link::Agent(a) => a.home.platform(),
        }
    }

    /// The request types the other side said it takes (empty from a CtrlProxy that doesn't say).
    pub(super) fn supported(&self) -> &[String] {
        match self {
            Link::CtrlProxy(c) => c.supported_commands(),
            Link::Agent(a) => &a.supported,
        }
    }

    /// Why a request of type `kind` can't be sent, when it can't.
    pub(super) fn lacks(&self, kind: &str) -> Option<String> {
        let supported = self.supported();
        if supported.is_empty() || supported.iter().any(|c| c == kind) {
            return None;
        }
        Some(match self {
            Link::CtrlProxy(_) => format!("this CtrlProxy doesn't decode `{kind}`: update the CtrlProxy app on the device"),
            Link::Agent(a) if matches!(a.home, Home::Simulator) => {
                format!("this prototype agent doesn't decode `{kind}`: rebuild it (`scripts/ondevice-build.sh ios:prototype-agent`)")
            }
            Link::Agent(_) => format!("an app on host ART doesn't decode `{kind}`"),
        })
    }

    /// The folder a media file may be left in for the other side, when it is one this host can write to
    /// and the other side takes files that way.
    pub(super) fn media_dir(&self) -> Option<&Path> {
        match self {
            Link::Agent(a) if a.supported.iter().any(|c| c == agent::COMMIT_FILE) => a.media_dir.as_deref(),
            _ => None,
        }
    }

    /// Push events that arrived while a request waited, oldest first.
    pub(super) fn take_events(&mut self) -> Vec<Incoming> {
        match self {
            Link::CtrlProxy(c) => c.take_events(),
            Link::Agent(a) => a.events.drain(..).collect(),
        }
    }

    /// The next push event, waiting up to `timeout` for one; `None` when none came.
    pub(super) fn next_event(&mut self, timeout: Duration) -> Result<Option<Incoming>, LinkError> {
        match self {
            Link::CtrlProxy(c) => Ok(c.next_event(timeout)?),
            Link::Agent(a) => a.next_event(timeout),
        }
    }

    /// Sends `frame` as it is and waits for nothing: what the host answers a device's own request.
    pub(super) fn push(&mut self, frame: &str) -> Result<(), LinkError> {
        match self {
            Link::CtrlProxy(c) => Ok(c.push(frame)?),
            Link::Agent(a) => a.send(&format!("{frame}\n")),
        }
    }

    /// Sends `request` and waits for its reply, a refusal's too.
    pub(super) fn answer(&mut self, request: Request) -> Result<Reply, LinkError> {
        match self {
            Link::CtrlProxy(c) => Ok(c.answer(request)?),
            Link::Agent(a) => a.answer(request),
        }
    }
}

/// Where an agent's app runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Home {
    Simulator,
    HostArt,
}

impl Home {
    fn name(self) -> &'static str {
        match self {
            Home::Simulator => "the prototype agent",
            Home::HostArt => "the app on host ART",
        }
    }

    fn platform(self) -> ShownOn {
        match self {
            Home::Simulator => ShownOn::Ios,
            Home::HostArt => ShownOn::Android,
        }
    }
}

/// A connection to the prototype agent in one app.
pub(crate) struct Agent {
    home: Home,
    wire: Box<dyn Wire>,
    supported: Vec<String>,
    events: VecDeque<Incoming>,
    next_id: u64,
    call: Duration,
    /// [`agent::MEDIA_DIR`] in the app's container, when this host found it.
    media_dir: Option<PathBuf>,
    /// How many lines the app's agent sent, which the program around it counts too.
    lines: u64,
    said: Said,
    /// The app's instance and its last event that was read, to acknowledge with the next request.
    unacknowledged: Option<(String, u64)>,
    instance: Option<String>,
}

/// What the program around an app on host ART said last.
#[derive(Default)]
struct Said {
    started: Option<Value>,
    failed: Option<String>,
    screen: Option<Value>,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl Agent {
    /// Connects to the agent on `port` and authenticates with `token`; `call` is how long a request
    /// may wait for its reply.
    pub(crate) fn connect(port: u16, token: &str, connect: Duration, call: Duration) -> Result<Agent, String> {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let stream = TcpStream::connect_timeout(&addr, connect).map_err(|e| format!("{addr}: {e}"))?;
        stream.set_nodelay(true).ok();
        stream.set_write_timeout(Some(call)).map_err(|e| e.to_string())?;
        Agent::greet(Home::Simulator, Box::new(Socket { reader: BufReader::new(stream), partial: Vec::new() }), token, connect, call)
    }

    /// The agent of an app this host runs, over the streams the app reads and writes; `connect` is how long it may take
    /// to start and answer.
    pub(crate) fn over_streams(
        to: impl Write + Send + 'static,
        from: impl Read + Send + 'static,
        token: &str,
        connect: Duration,
        call: Duration,
    ) -> Result<Agent, String> {
        Agent::greet(Home::HostArt, Box::new(Streams::new(to, from, call)?), token, connect, call)
    }

    fn greet(home: Home, wire: Box<dyn Wire>, token: &str, connect: Duration, call: Duration) -> Result<Agent, String> {
        let mut a = Agent {
            home,
            wire,
            supported: Vec::new(),
            events: VecDeque::new(),
            next_id: 1,
            call,
            media_dir: None,
            lines: 0,
            said: Said::default(),
            unacknowledged: None,
            instance: None,
        };
        a.send(&agent::hello(token)).map_err(|e| e.to_string())?;
        let line = a.agent_line(Instant::now() + connect).map_err(|e| e.to_string())?.ok_or("it didn't answer its hello in time")?;
        let hello = agent::parse_hello_result(&line)?;
        a.supported = hello.capabilities;
        a.instance = hello.app_instance_id;
        // One request under two names: see `answer`.
        if a.supported.iter().any(|c| c == AGENT_STATUS) {
            a.supported.push(INSPECT.to_owned());
        }
        Ok(a)
    }

    /// The same connection, to an app whose data container is `container`.
    pub(crate) fn in_container(mut self, container: Option<&Path>) -> Agent {
        self.media_dir = container.map(|c| c.join(agent::MEDIA_DIR));
        self
    }

    fn send(&mut self, line: &str) -> Result<(), LinkError> {
        self.wire.send(line).map_err(|e| LinkError::Dead(format!("sending to {}: {e}", self.home.name())))
    }

    /// The next line, or `None` when `end` passes first; what came of an unfinished one is kept.
    fn line(&mut self, end: Instant) -> Result<Option<String>, LinkError> {
        self.wire.line(end).map_err(|broken| {
            let who = self.home.name();
            LinkError::Dead(match broken {
                Broken::Closed if self.home == Home::Simulator => "the app with the prototype agent closed the connection".into(),
                Broken::Closed => format!("{who} ended"),
                Broken::TooLong(max) => format!("{who} sent a line over {max} bytes"),
                Broken::TooMuch => format!("{who} said more than {MAX_UNREAD} bytes between two calls"),
                Broken::Io(e) => format!("reading from {who}: {e}"),
            })
        })
    }

    /// The next frame, or `None` when `end` passes first. A line that is no frame is skipped.
    fn read(&mut self, end: Instant) -> Result<Option<Incoming>, LinkError> {
        while let Some(line) = self.agent_line(end)? {
            if let Ok(message) = Incoming::parse(&line) {
                self.note_event(&message);
                return Ok(Some(message));
            }
        }
        Ok(None)
    }

    /// The next line of the app's agent. Those of the program around it are taken note of on the way; one that says the
    /// app failed ends the connection.
    fn agent_line(&mut self, end: Instant) -> Result<Option<String>, LinkError> {
        while let Some(line) = self.line(end)? {
            if !self.heard(&line)? {
                self.lines += 1;
                return Ok(Some(line));
            }
        }
        Ok(None)
    }

    /// Whether `line` is one of the program around an app on host ART, which is then noted.
    fn heard(&mut self, line: &str) -> Result<bool, LinkError> {
        if self.home != Home::HostArt || !line.contains("\"host\"") {
            return Ok(false);
        }
        let Some(said) = serde_json::from_str::<Value>(line).ok().filter(|v| v["type"] == "host") else { return Ok(false) };
        match said["event"].as_str() {
            Some("started") => self.said.started = Some(said),
            Some("screen") => self.said.screen = Some(said),
            Some("failed") => {
                let why = said["error"].as_str().unwrap_or("it didn't say why").to_owned();
                self.said.failed = Some(why.clone());
                return Err(LinkError::Dead(format!("the app on host ART failed: {why}")));
            }
            _ => {}
        }
        Ok(true)
    }

    /// An app keeps its events until they are acknowledged, and drops the oldest when they are too many.
    fn note_event(&mut self, message: &Incoming) {
        if self.home == Home::HostArt
            && let Incoming::Message { kind, body, .. } = message
            && kind == "prototype_event"
            && let (Some(instance), Some(sequence)) = (&self.instance, body.get("sequence").and_then(Value::as_u64))
        {
            self.unacknowledged = Some((instance.clone(), sequence));
        }
    }

    /// Waits until `end` for `there` to find what it looks for in what was said, and keeps the events on the way.
    fn until(&mut self, end: Instant, there: impl Fn(&Said) -> Option<Value>) -> Result<Option<Value>, LinkError> {
        loop {
            if let Some(found) = there(&self.said) {
                return Ok(Some(found));
            }
            let Some(line) = self.line(end)? else { return Ok(None) };
            if !self.heard(&line)? {
                self.lines += 1;
                if let Ok(message) = Incoming::parse(&line) {
                    self.note_event(&message);
                    self.keep(message);
                }
            }
        }
    }

    fn keep(&mut self, event: Incoming) {
        if event.request_id().is_some() {
            return;
        }
        if self.events.len() == EVENT_BACKLOG {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    /// What the app on host ART showed first, once it has come to rest.
    pub(super) fn started(&mut self, wait: Duration) -> Result<Option<Value>, LinkError> {
        self.until(Instant::now() + wait, |said| said.started.clone())
    }

    /// What the app on host ART shows since its last answer that was read; `None` when it doesn't say within `wait`.
    pub(super) fn screen(&mut self, wait: Duration) -> Result<Option<Value>, LinkError> {
        let after = self.lines;
        self.until(Instant::now() + wait, |said| said.screen.clone().filter(|s| s["lines"].as_u64().is_some_and(|n| n >= after)))
    }

    fn next_event(&mut self, timeout: Duration) -> Result<Option<Incoming>, LinkError> {
        if let Some(event) = self.events.pop_front() {
            return Ok(Some(event));
        }
        let end = Instant::now() + timeout;
        while let Some(message) = self.read(end)? {
            // A reply that came after its call gave up is skipped.
            if message.request_id().is_none() {
                return Ok(Some(message));
            }
        }
        Ok(None)
    }

    fn answer(&mut self, mut request: Request) -> Result<Reply, LinkError> {
        let inspect = request.kind == INSPECT;
        if inspect {
            request.kind = AGENT_STATUS;
        }
        let kind = request.kind;
        let id = format!("simee-{}", self.next_id);
        self.next_id += 1;
        let acknowledged = self
            .unacknowledged
            .take()
            .map(|(instance, sequence)| format!("{}\n", json!({"type": "ack", "appInstanceId": instance, "sequence": sequence})));
        self.send(&(acknowledged.unwrap_or_default() + &request.with_id(id.as_str()).encode() + "\n"))?;
        let end = Instant::now() + self.call;
        loop {
            let Some(message) = self.read(end)? else {
                return Err(LinkError::Failed(format!(
                    "{} didn't reply to {kind} within {}s (is the app paused or in the background?)",
                    self.home.name(),
                    self.call.as_secs_f32()
                )));
            };
            match message {
                Incoming::Message { kind, request_id: Some(got), mut body } if got == id => {
                    if inspect && let Some(status) = body.remove("status") {
                        // The agent holds one prototype, and says so when it shows none.
                        let shown = status["shown"] == Value::Bool(true);
                        body.insert("prototypes".into(), if shown { json!([status]) } else { json!([]) });
                    }
                    return Ok(Reply { kind, body });
                }
                Incoming::Message { request_id: Some(_), .. } => {}
                event => self.keep(event),
            }
        }
    }
}

/// Why no more lines come.
enum Broken {
    Closed,
    TooLong(usize),
    TooMuch,
    Io(std::io::Error),
}

/// What an agent's lines go over.
trait Wire: Send {
    fn send(&mut self, line: &str) -> std::io::Result<()>;

    /// The next line, or `None` when `end` passes first; what came of an unfinished one is kept.
    fn line(&mut self, end: Instant) -> Result<Option<String>, Broken>;
}

struct Socket {
    reader: BufReader<TcpStream>,
    /// The line being read: what came of it before a wait ran out.
    partial: Vec<u8>,
}

impl Wire for Socket {
    fn send(&mut self, line: &str) -> std::io::Result<()> {
        self.reader.get_mut().write_all(line.as_bytes())
    }

    fn line(&mut self, end: Instant) -> Result<Option<String>, Broken> {
        loop {
            // A zero read timeout is an error on some platforms.
            let left = end.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
            self.reader.get_ref().set_read_timeout(Some(left)).map_err(Broken::Io)?;
            match fill_line(&mut self.reader, &mut self.partial, MAX_LINE) {
                Ok(line) => return Ok(Some(line)),
                Err(Broken::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    if Instant::now() >= end {
                        return Ok(None);
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }
}

/// Reads on into `partial` until it is a whole line of at most `max` bytes, and takes it.
fn fill_line(reader: &mut impl BufRead, partial: &mut Vec<u8>, max: usize) -> Result<String, Broken> {
    loop {
        let room = (max + 1).saturating_sub(partial.len()) as u64;
        match reader.by_ref().take(room).read_until(b'\n', partial) {
            Ok(_) if partial.last() == Some(&b'\n') => return Ok(String::from_utf8_lossy(&std::mem::take(partial)).into_owned()),
            Ok(_) if partial.len() > max => return Err(Broken::TooLong(max)),
            Ok(_) => return Err(Broken::Closed),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(Broken::Io(e)),
        }
    }
}

/// The two directions to a process, which may have no timeouts: a thread each reads and writes, and both end with it.
struct Streams {
    lines: Receiver<Result<String, Broken>>,
    /// How many bytes of them wait.
    unread: Arc<AtomicUsize>,
    out: SyncSender<Vec<u8>>,
    written: Receiver<std::io::Result<()>>,
    /// How long the process may take to read a line.
    patience: Duration,
}

impl Streams {
    fn new(mut to: impl Write + Send + 'static, from: impl Read + Send + 'static, patience: Duration) -> Result<Streams, String> {
        let (said, lines) = channel();
        let unread = Arc::new(AtomicUsize::new(0));
        let (out, given) = sync_channel::<Vec<u8>>(0);
        let (done, written) = sync_channel(1);
        let thread = |name: &str| std::thread::Builder::new().name(name.into());
        let waiting = unread.clone();
        thread("prototype-read")
            .spawn(move || {
                let mut reader = BufReader::new(from);
                loop {
                    let mut line = fill_line(&mut reader, &mut Vec::new(), MAX_APP_LINE);
                    if let Ok(more) = &line
                        && waiting.fetch_add(more.len(), Ordering::Relaxed) + more.len() > MAX_UNREAD
                    {
                        line = Err(Broken::TooMuch);
                    }
                    let last = line.is_err();
                    if said.send(line).is_err() || last {
                        return;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        thread("prototype-write")
            .spawn(move || {
                for line in given {
                    let wrote = to.write_all(&line).and_then(|()| to.flush());
                    let last = wrote.is_err();
                    if done.send(wrote).is_err() || last {
                        return;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Streams { lines, unread, out, written, patience })
    }
}

impl Wire for Streams {
    fn send(&mut self, line: &str) -> std::io::Result<()> {
        let ended = || std::io::Error::from(ErrorKind::BrokenPipe);
        self.out.send(line.as_bytes().to_vec()).map_err(|_| ended())?;
        match self.written.recv_timeout(self.patience) {
            Ok(wrote) => wrote,
            Err(RecvTimeoutError::Timeout) => Err(ErrorKind::TimedOut.into()),
            Err(RecvTimeoutError::Disconnected) => Err(ended()),
        }
    }

    fn line(&mut self, end: Instant) -> Result<Option<String>, Broken> {
        match self.lines.recv_timeout(end.saturating_duration_since(Instant::now())) {
            Ok(Ok(line)) => {
                self.unread.fetch_sub(line.len(), Ordering::Relaxed);
                Ok(Some(line))
            }
            Ok(Err(e)) => Err(e),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(Broken::Closed),
        }
    }
}

#[cfg(test)]
#[path = "link_tests.rs"]
mod tests;
