//! iOS observation (#2118): runs the in-device accessibility helper and asks it for the screen.
//!
//! The helper ([`AXSERVER_SOURCE`], built by the caller for the device's simulator SDK with
//! [`AXSERVER_ENTITLEMENTS`] linked into `__TEXT,__entitlements`, as the hinge relay is) reads
//! SpringBoard's tree and each on-screen app's the way XCTest does, and listens on a Unix socket at a
//! short host path. [`AxServer::start`] spawns it with [`Device::exec_piped`] (the `spawnWithPath:`
//! of [`Device::spawn`]) and connects; [`AxServer::observe`] sends one request and parses the
//! answer with `sim_core::a11y::ios_ax`; dropping the server closes the helper's stdin, and it
//! exits at EOF (it is killed if it hasn't within `END_WITHIN`). The framing and the parsing are
//! sim-core's; this is only the transport.
//!
//! A request whose answer doesn't arrive whole (a timeout, a refused length, a short read) breaks
//! the connection: the helper's late answer would otherwise be read as the next request's. The
//! stream is shut down and every later request fails; start a new server.
//!
//! The helper turns ApplicationAccessibility on for its first read when it is off, and turns it
//! back off when it exits at stdin's EOF; a device that already had it on keeps it on, unless it was
//! watched: [`AxServer::triggers`] and [`AxServer::settle`] make the helper create an AXObserver,
//! and a process that did turns ApplicationAccessibility and automation mode off when it exits
//! (while testmanagerd isn't running). `crate::axwatch` is the watch loop over them.
//!
//! Automation mode (#2120, `sim_core::a11y::ios_automation`): every start asks the helper for the
//! device's switches before anything changes them. [`AutomationMode::Report`] (the default) only
//! reports it: every observation says whether it was on, and nothing sets the switches when the
//! server is dropped. [`AutomationMode::Assert`] ([`AxServer::start_with`]) claims the device with
//! a marker in simee's state directory, turns automation mode on for the helper's life, and puts
//! the switches back when the server is dropped: it runs the helper again as a one-shot setter once
//! the helper has exited, so an observer's exit reset (which comes after the helper's own restore,
//! and even after SIGKILL) is undone, and retries it once. A restore that still fails releases the
//! marker. A marker whose owner is gone (pid and start time) or released is undone by the next
//! start on that device; one whose helper restored at its stdin's EOF (simee died) was removed by
//! the helper. Every read, write and removal of a marker holds its lock file.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use sim_core::a11y::ios_act;
pub use sim_core::a11y::ios_automation::Mode as AutomationMode;
use sim_core::a11y::ios_automation::{self, Found, Marker, Switches};
use sim_core::a11y::ios_ax::{self, Defaults, Observation, Reply, Screen};
use sim_core::a11y::screen_reader;
use sim_core::a11y::watch::{self, IosWatchMessage, Settled, pokes::Event};

use crate::{Device, Error, Result};

/// The in-device program's source and the entitlements it is linked with.
pub const AXSERVER_SOURCE: &str = include_str!("../native/axserver.m");
pub const AXSERVER_ENTITLEMENTS: &str = include_str!("../native/axserver.entitlements");

/// How long the helper may take to load its frameworks and listen.
const READY_WITHIN: Duration = Duration::from_secs(10);
/// How long a request may take to go out.
const WRITE_WITHIN: Duration = Duration::from_secs(5);
/// How long an `act` waits for the app's answer (plus [`ANSWER_SLACK`]).
const ACT_WITHIN: Duration = Duration::from_secs(5);
/// How long the helper asks the elements of a read which one has the screen reader's focus. It stops
/// asking then; the answer gets [`ANSWER_SLACK`] more, for a call it was in.
const FOCUS_WITHIN: Duration = Duration::from_secs(5);
/// How long an answer may take beyond the helper's own retry wait: a first read after an app
/// launched took a few hundred milliseconds in the spikes, a web page's one more call each.
const ANSWER_SLACK: Duration = Duration::from_secs(30);
/// How long dropping the server waits for the helper to exit at EOF before killing it.
const END_WITHIN: Duration = Duration::from_secs(1);
/// `sockaddr_un.sun_path`'s size on Darwin, its terminating NUL included.
const SUN_PATH: usize = 104;
/// How long the one-shot setter may take (it holds the switches for 300 ms).
const SET_WITHIN: Duration = Duration::from_secs(10);
/// How long a failed restore waits before its one retry.
const RETRY_AFTER: Duration = Duration::from_millis(500);
/// The directory under simee's state directory that holds the assert markers.
const MARKER_DIR: &str = "ios-automation";
/// An assert's refusal ([`Error::Invalid`]) where there is no state directory for its marker (no
/// `HOME` and no `SIMEE_STATE_DIR`); [`needs_state_dir`] tells it.
pub const NO_STATE_DIR: &str = "asserting automation mode needs simee's state directory for its marker (set SIMEE_STATE_DIR)";

/// Whether `e` is an assert's refusal for want of a state directory for its marker
/// ([`NO_STATE_DIR`]): a caller that reads without asserting then can tell it from other errors.
pub fn needs_state_dir(e: &Error) -> bool {
    matches!(e, Error::Invalid(message) if message == NO_STATE_DIR)
}

/// Runs the helper as a one-shot setter on the device (after the helper exited): the switches it
/// left. Given `None` it only reads them. A test's stand-in records instead.
pub(crate) type Restorer = Box<dyn FnMut(Option<Switches>) -> Result<Switches> + Send>;

/// What the server knows and owes about the device's automation mode.
struct Automation {
    mode: AutomationMode,
    /// The switches as the helper found them; `None` when it couldn't say (a runtime without
    /// `_AXSAutomationEnabled`), and then nothing is restored.
    prior: Option<Switches>,
    /// Whether automation mode was on at the last answer that said.
    last: Option<bool>,
    /// The assert's marker and its token, removed once the switches are back.
    marker: Option<(PathBuf, String)>,
    restorer: Option<Restorer>,
}

impl Default for Automation {
    fn default() -> Self {
        Self { mode: AutomationMode::Report, prior: None, last: None, marker: None, restorer: None }
    }
}

/// Reads the interface's clockwise quarter turns from portrait now; `None` when it can't.
pub type TurnReader = Box<dyn FnMut() -> Option<u8> + Send>;

/// How many reads an [`AxServer::observe`] makes at most while the interface turns under it.
const TURN_READS: u32 = 3;

/// A running accessibility helper on one device.
pub struct AxServer {
    /// The helper's pid; `None` for a test's stand-in, which nothing may signal.
    pid: Option<i32>,
    /// The helper's stdin: dropping it is how the helper is stopped.
    stdin: Option<std::io::PipeWriter>,
    stream: UnixStream,
    socket: PathBuf,
    /// Closed when the helper's stdout reaches EOF (it has exited).
    exited: mpsc::Receiver<()>,
    /// The device's UDID, to find its SpringBoard per request (it may restart).
    udid: Option<String>,
    screen: Screen,
    wait_ms: u64,
    /// How long an answer may take beyond `wait_ms`.
    slack: Duration,
    /// Why the connection broke, once a request's answer didn't arrive whole.
    broken: Option<String>,
    automation: Automation,
    /// Whether [`AxServer::stop`] ran.
    stopped: bool,
    turns: Option<TurnReader>,
}

impl AxServer {
    /// Starts `program` (the built [`AXSERVER_SOURCE`]) on `device`, which must be booted, and
    /// connects to it. A helper that says a framework, class or symbol is missing is
    /// [`Error::Unavailable`].
    pub fn start(device: &Device, program: &Path) -> Result<Self> {
        Self::start_with(device, program, AutomationMode::Report)
    }

    /// [`AxServer::start`], with what the helper does about automation mode. Asserting it is
    /// refused (`busy: ...`) while another simee process asserts it on the device, and is
    /// `Error::Service { op: "automation", .. }` on a runtime that can't set it (the claim is
    /// released then). A marker left by a simee process that is gone, or released, is undone
    /// first, whatever `mode` is.
    pub fn start_with(device: &Device, program: &Path, mode: AutomationMode) -> Result<Self> {
        let udid = device.udid();
        let mut restorer = setter(device, program)?;
        let marker = marker_path(&udid);
        if let Some(path) = &marker {
            recover(path, &udid, mode, &mut restorer)?;
        }
        let mut server = Self::start_helper(device, program)?;
        server.begin_automation(mode, marker, restorer)?;
        Ok(server)
    }

    fn start_helper(device: &Device, program: &Path) -> Result<Self> {
        let ty = device.device_type()?;
        if !(ty.screen_scale > 0.0 && ty.screen_width >= 1.0 && ty.screen_height >= 1.0) {
            return Err(Error::Unusable(format!("{}: the device type gives no screen size and scale", ty.name)));
        }
        let screen =
            Screen { scale: ty.screen_scale, width_px: ty.screen_width.round() as u32, height_px: ty.screen_height.round() as u32 };
        let path = program.to_str().ok_or_else(|| Error::Invalid(format!("{}: not UTF-8", program.display())))?;
        let socket = socket_path()?;
        let arg = socket.to_str().ok_or_else(|| Error::Invalid(format!("{}: not UTF-8", socket.display())))?.to_string();
        let (pid, input, output) = device.exec_piped(path, &[arg], &[])?;
        Self::from_parts(Some(pid), input, output, socket, Some(device.udid()), screen)
    }

    /// The server around an already started helper: its pid, stdin and stdout, and the socket it
    /// was told to listen on. The seam `start` goes through, so a test drives a stand-in.
    pub(crate) fn from_parts(
        pid: Option<i32>,
        input: std::io::PipeWriter,
        output: impl Read + Send + 'static,
        socket: PathBuf,
        udid: Option<String>,
        screen: Screen,
    ) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let (exited_tx, exited) = mpsc::channel::<()>();
        std::thread::Builder::new()
            .name("axserver-out".into())
            .spawn(move || {
                // The first line says whether it listens; the rest is drained so the helper never
                // blocks on a full pipe. `exited_tx` drops at EOF.
                let mut reader = BufReader::new(output);
                let mut first = String::new();
                drop(tx.send(reader.read_line(&mut first).map(|_| first)));
                for _ in reader.lines() {}
                drop(exited_tx);
            })
            .map_err(|e| Error::Invalid(format!("thread: {e}")))?;
        let unready = |message: String| {
            if let Some(pid) = pid.filter(|&p| p > 0) {
                crate::procs::signal(pid, libc::SIGKILL).ok();
            }
            std::fs::remove_file(&socket).ok();
            Err(Error::Service { op: "accessibility helper", message })
        };
        match rx.recv_timeout(READY_WITHIN) {
            Ok(Ok(line)) if line.trim() == "ready" => {}
            Ok(Ok(line)) if line.trim_start().starts_with("unavailable:") => {
                let what = line.trim().trim_start_matches("unavailable:").trim().to_string();
                if let Some(pid) = pid.filter(|&p| p > 0) {
                    crate::procs::signal(pid, libc::SIGKILL).ok();
                }
                return Err(Error::Unavailable(format!("accessibility helper: {what}")));
            }
            Ok(Ok(line)) if line.is_empty() => return unready("the helper exited before it listened".into()),
            Ok(Ok(line)) => return unready(line.trim().to_string()),
            Ok(Err(e)) => return unready(format!("reading the helper: {e}")),
            Err(_) => return unready(format!("the helper wasn't listening in {}s", READY_WITHIN.as_secs())),
        }
        let stream = match UnixStream::connect(&socket) {
            Ok(s) => s,
            Err(e) => return unready(format!("connecting to {}: {e}", socket.display())),
        };
        stream.set_write_timeout(Some(WRITE_WITHIN)).ok();
        Ok(Self {
            pid,
            stdin: Some(input),
            stream,
            socket,
            exited,
            udid,
            screen,
            wait_ms: ios_ax::DEFAULT_WAIT_MS,
            slack: ANSWER_SLACK,
            broken: None,
            automation: Automation::default(),
            stopped: false,
            turns: None,
        })
    }

    /// Reads the device's switches through the helper and, asserting, claims the device with
    /// `marker` (created, never overwritten) and turns automation mode on. `restorer` puts the
    /// switches back when the server is dropped.
    pub(crate) fn begin_automation(&mut self, mode: AutomationMode, marker: Option<PathBuf>, restorer: Restorer) -> Result<()> {
        let found = match self.request_raw(&ios_automation::request(AutomationMode::Report), Duration::ZERO) {
            Ok(body) => ios_automation::parse_answer(&body).map_err(|e| automation_error(&e)),
            Err(e) => Err(e),
        };
        let answer = match (found, mode) {
            (Ok(a), _) => a,
            // An older runtime (or helper) that can't say: report nothing, restore nothing.
            (Err(_), AutomationMode::Report) if self.broken.is_none() => return Ok(()),
            (Err(e), _) => return Err(e),
        };
        self.automation = Automation {
            mode: AutomationMode::Report,
            prior: Some(answer.prior),
            last: Some(answer.now.automation),
            marker: None,
            restorer: Some(restorer),
        };
        if mode == AutomationMode::Report {
            return Ok(());
        }
        self.assert_with(marker)
    }

    /// Turns a reporting server into an asserting one ([`AutomationMode::Assert`], as
    /// [`AxServer::start_with`] would have started it): it reads the switches again (the prior an
    /// assert puts back is what they are now), claims the device and turns automation mode on.
    /// Nothing happens when it already asserts. Refused as `start_with` refuses an assert; a
    /// refusal leaves it reporting.
    ///
    /// The device's marker is looked at first, as `start_with` does: a live holder's refuses it
    /// (`busy: ...`) without asking the helper anything, and one whose owner is gone or released
    /// is undone (a marker that can't be is refused, not `busy`: no holder will let it go). A
    /// holder removes its marker only once its switches are back, so with none there the prior
    /// read next is the device's own, never a holder's on that this assert would then put back
    /// at its stop.
    pub fn assert_automation(&mut self) -> Result<()> {
        let marker = self.udid.as_deref().and_then(marker_path);
        self.assert_automation_at(marker)
    }

    /// [`AxServer::assert_automation`] with its marker at `marker`.
    fn assert_automation_at(&mut self, marker: Option<PathBuf>) -> Result<()> {
        if self.automation.mode == AutomationMode::Assert {
            return Ok(());
        }
        let Some(restorer) = self.automation.restorer.as_mut() else {
            return Err(automation_error("this runtime's helper can't say whether automation mode is on, so it can't assert it"));
        };
        let path = marker.ok_or_else(|| Error::Invalid(NO_STATE_DIR.into()))?;
        recover(&path, self.udid.as_deref().unwrap_or_default(), AutomationMode::Assert, restorer).map_err(undo_refused)?;
        let body = self.request_raw(&ios_automation::request(AutomationMode::Report), Duration::ZERO)?;
        let answer = ios_automation::parse_answer(&body).map_err(|e| automation_error(&e))?;
        self.automation.prior = Some(answer.prior);
        self.automation.last = Some(answer.now.automation);
        self.assert_with(Some(path))
    }

    /// The assert half of [`AxServer::begin_automation`], once the prior is known.
    fn assert_with(&mut self, marker: Option<PathBuf>) -> Result<()> {
        let udid = self.udid.clone().unwrap_or_default();
        let Some(prior) = self.automation.prior else {
            return Err(automation_error("the device's switches weren't read, so an assert couldn't put them back"));
        };
        let path = marker.ok_or_else(|| Error::Invalid(NO_STATE_DIR.into()))?;
        let me = owner();
        let token = format!("{}-{}-{}", me.0, me.1, NEXT_TOKEN.fetch_add(1, Ordering::Relaxed));
        let marker = Marker { udid: udid.clone(), owner_pid: me.0, owner_start_ns: me.1, token: token.clone(), prior, turned_off: false };
        claim(&path, &marker, &udid)?;
        // Held from here: a failure below still puts the switches back when the server drops.
        self.automation.mode = AutomationMode::Assert;
        self.automation.marker = Some((path.clone(), token.clone()));
        let lock = lock_path(&path);
        let request = ios_automation::assert_request(&path.to_string_lossy(), &lock.to_string_lossy(), &token);
        let body = self.request_raw(&request, Duration::ZERO)?;
        let now = match ios_automation::parse_answer(&body) {
            Ok(now) => now,
            Err(e) => {
                // The helper refused (a runtime without the setter): it changed nothing, so there
                // is nothing to restore and the claim goes.
                self.automation.mode = AutomationMode::Report;
                if let Some((path, token)) = self.automation.marker.take() {
                    finish(&path, &token, true);
                }
                return Err(automation_error(&e));
            }
        };
        if !now.now.automation {
            return Err(automation_error("the helper asserted automation mode, but the device still says off"));
        }
        self.automation.last = Some(true);
        Ok(())
    }

    /// What the helper does about automation mode.
    pub fn automation_mode(&self) -> AutomationMode {
        self.automation.mode
    }

    /// Whether the device's automation mode was on at the helper's last answer that said; `None`
    /// before one did, or on a runtime that can't say.
    pub fn automation(&self) -> Option<bool> {
        self.automation.last
    }

    /// How long the helper keeps retrying a process whose accessibility server is still loading
    /// (default [`ios_ax::DEFAULT_WAIT_MS`]).
    pub fn set_wait(&mut self, wait: Duration) {
        self.wait_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
    }

    /// The helper's pid inside the device.
    pub fn pid(&self) -> Option<i32> {
        self.pid
    }

    /// The screen the helper's frames are converted for: its size in pixels, and its pixels per
    /// point as of the last read (the device type's before one).
    pub fn screen(&self) -> Screen {
        self.screen
    }

    /// The device's UDID; `None` for a test's stand-in.
    pub fn udid(&self) -> Option<&str> {
        self.udid.as_deref()
    }

    /// Has every [`AxServer::observe`] look at the interface's turn before and after its read.
    pub fn read_turns_with(&mut self, turns: TurnReader) {
        self.turns = Some(turns);
    }

    /// Every window on screen with its tree: SpringBoard's (alerts included) and each on-screen
    /// app's (its keyboard included), web content hung under its host. With a turn reader
    /// ([`AxServer::read_turns_with`]), a read during which the interface turned is made again
    /// (three times in all), and the answer's `turn` says how it ended (#4455).
    pub fn observe(&mut self) -> Result<Observation> {
        let Some(mut turns) = self.turns.take() else { return self.observe_once() };
        let read = self.observe_steady(&mut turns);
        self.turns = Some(turns);
        read
    }

    fn observe_steady(&mut self, turns: &mut TurnReader) -> Result<Observation> {
        let mut before = turns();
        let mut left = TURN_READS;
        loop {
            let mut o = self.observe_once()?;
            let after = turns();
            o.turn = ios_ax::turn_over_read(before, after);
            left -= 1;
            if left == 0 || !matches!(o.turn, Some(ios_ax::Turn::Turning(_))) {
                return Ok(o);
            }
            before = after;
        }
    }

    fn observe_once(&mut self) -> Result<Observation> {
        let shell = self.udid.as_deref().and_then(shell);
        match self.request(&ios_ax::observe_request(shell, self.wait_ms))? {
            Reply::Observation(o) => {
                if o.automation.is_some() {
                    self.automation.last = o.automation;
                }
                self.screen.scale = o.scale.unwrap_or(self.screen.scale);
                Ok(o)
            }
            Reply::Pong => Err(service("the helper answered pong to observe".into())),
        }
    }

    /// Performs one accessibility action on an element the last [`AxServer::observe`] read, named
    /// by its identity (`native.ax_id`): `body` is `sim_a11y::ios_act::request`'s JSON (#2429). A helper
    /// whose last read no longer holds it answers `stale: ...`; a runtime without the action calls
    /// `unsupported: ...`. The action may have run when the answer is lost: the error says so.
    pub fn act(&mut self, body: &[u8]) -> Result<ios_act::Acted> {
        // A connection that broke earlier sends nothing: that error is the plain one.
        let sent = self.broken.is_none();
        let answer = self.request_raw(body, ACT_WITHIN).map_err(|e| match e {
            Error::Service { op, message } if sent => {
                Error::Service { op, message: format!("ambiguous: the action may or may not have run: {message}") }
            }
            e => e,
        })?;
        ios_act::parse_acted(&answer).map_err(|message| Error::Service { op: "act", message })
    }

    /// Where the app wants the element `ax_id` of the last read pressed, as parts of its box
    /// ([`ios_act::parse_point`]); `None` when it doesn't say.
    pub fn activation_point(&mut self, ax_id: &str) -> Option<(f64, f64)> {
        let answer = self.request_raw(ios_act::point_request(ax_id).to_string().as_bytes(), ACT_WITHIN).ok()?;
        ios_act::parse_point(&answer)
    }

    /// The element of the last read that has the screen reader's focus
    /// ([`screen_reader::parse_focus`]), and how each process answered.
    pub fn reader_focus(&mut self) -> Result<screen_reader::IosFocus> {
        let answer = self.request_raw(&screen_reader::focus_request(FOCUS_WITHIN), FOCUS_WITHIN)?;
        screen_reader::parse_focus(&answer).map_err(|message| Error::Service { op: "reader_focus", message })
    }

    /// Breaks the connection to the helper, as a request that timed out does: the drop then sends
    /// nothing and stops the helper by its stdin alone. For tests of that path.
    #[doc(hidden)]
    pub fn break_connection(&mut self) {
        self.stream.shutdown(std::net::Shutdown::Both).ok();
        self.broken = Some("broken on purpose".into());
    }

    /// Whether the helper answers.
    pub fn ping(&mut self) -> Result<()> {
        match self.request(&ios_ax::ping_request())? {
            Reply::Pong => Ok(()),
            Reply::Observation(_) => Err(service("the helper answered an observation to ping".into())),
        }
    }

    /// The socket the helper listens on: [`Prefs::connect`] opens a connection of its own there.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Settles the screen before a read (owner decision C on #2119): when the device's automation
    /// mode is already on, the helper runs the run-loop-idle and animations-done actions on each
    /// app on screen and waits up to `wait` for their answers; otherwise it answers at once with
    /// `automation: false` and runs nothing. It never turns automation mode on.
    pub fn settle(&mut self, wait: Duration) -> Result<Settled> {
        let springboard = self.udid.as_deref().and_then(shell).map(|(pid, _)| pid);
        let wait_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
        let body = self.request_raw(&watch::ios_settle_request(springboard, wait_ms), wait)?;
        match watch::parse_ios_watch(&body).map_err(service)? {
            IosWatchMessage::Settled(s) => {
                self.automation.last = Some(s.automation);
                Ok(s)
            }
            other => Err(service(format!("the helper answered {other:?} to settle"))),
        }
    }

    /// Opens the helper's trigger stream on a second connection: each notification that should
    /// lead to a read arrives on `tx` as [`Event::Trigger`], each transient UI event (#3048, an
    /// announcement) as [`Event::Ui`] stamped with when it arrived, and [`Event::Ended`] when the
    /// stream ends. Answers whether the device's automation mode is on. Dropping the [`Triggers`] closes
    /// the stream.
    pub fn triggers(&mut self, tx: mpsc::Sender<Event>) -> Result<(Triggers, bool)> {
        let mut stream = UnixStream::connect(&self.socket).map_err(|e| service(format!("connecting to the helper: {e}")))?;
        stream.set_write_timeout(Some(WRITE_WITHIN)).ok();
        stream.set_read_timeout(Some(READY_WITHIN)).ok();
        let frame = ios_ax::encode_frame(&watch::ios_watch_request()).map_err(Error::Invalid)?;
        stream.write_all(&frame).map_err(|e| service(format!("sending to the helper: {e}")))?;
        let first = read_frame(&mut stream).map_err(|e| service(read_error(&e, READY_WITHIN)))?;
        let automation = match watch::parse_ios_watch(&first).map_err(service)? {
            IosWatchMessage::Watching { automation, .. } => automation,
            other => return Err(service(format!("the helper answered {other:?} to watch"))),
        };
        self.automation.last = Some(automation);
        stream.set_read_timeout(None).ok();
        let mut reader = stream.try_clone().map_err(|e| service(format!("the trigger stream: {e}")))?;
        let thread = std::thread::Builder::new()
            .name("axserver-triggers".into())
            .spawn(move || {
                let why = loop {
                    let body = match read_frame(&mut reader) {
                        Ok(b) => b,
                        Err(e) => break read_error(&e, Duration::ZERO),
                    };
                    match watch::parse_ios_watch(&body) {
                        Ok(IosWatchMessage::Trigger(cause)) => {
                            if tx.send(Event::Trigger(cause)).is_err() {
                                return;
                            }
                        }
                        Ok(IosWatchMessage::Event(raw)) => {
                            if tx.send(Event::Ui { raw, captured_ns: sim_hostclock::mono_ns() }).is_err() {
                                return;
                            }
                        }
                        Ok(other) => break format!("the helper sent {other:?} on its trigger stream"),
                        Err(e) => break e,
                    }
                };
                tx.send(Event::Ended(why)).ok();
            })
            .map_err(|e| Error::Invalid(format!("thread: {e}")))?;
        Ok((Triggers { stream, thread: Some(thread) }, automation))
    }

    fn request(&mut self, body: &[u8]) -> Result<Reply> {
        let wait = Duration::from_millis(self.wait_ms);
        let answer = self.request_raw(body, wait)?;
        ios_ax::parse(&answer, self.screen).map_err(service)
    }

    /// Sends one request and reads its answer's body, allowing `wait` plus the slack for it.
    fn request_raw(&mut self, body: &[u8], wait: Duration) -> Result<Vec<u8>> {
        if let Some(why) = &self.broken {
            return Err(service(format!("the connection to the helper broke earlier ({why}); start a new one")));
        }
        let frame = ios_ax::encode_frame(body).map_err(Error::Invalid)?;
        let answer = self.exchange(&frame, wait.saturating_add(self.slack)).inspect_err(|why| {
            // The answer may still be on its way, or half read: nothing after it can be trusted.
            self.stream.shutdown(std::net::Shutdown::Both).ok();
            self.broken = Some(why.clone());
        });
        answer.map_err(service)
    }

    /// Sends one frame and reads one answer's body whole.
    fn exchange(&mut self, frame: &[u8], within: Duration) -> std::result::Result<Vec<u8>, String> {
        self.stream.write_all(frame).map_err(|e| format!("sending to the helper: {e}"))?;
        self.stream.set_read_timeout(Some(within)).ok();
        read_frame(&mut self.stream).map_err(|e| read_error(&e, within))
    }
}

/// A connection of its own to a running helper, for preferences alone (#2744): the helper serves
/// each connection on its own thread and answers `defaults` without its request lock, so a
/// preference never waits behind an observation or a settle on the server's connection, and the
/// caller needn't hold the server's lock either.
pub struct Prefs {
    stream: UnixStream,
}

/// Why a [`Prefs`] request has no answer.
#[derive(Debug)]
pub enum PrefsError {
    /// Nothing reached the helper, or it refused the request: nothing changed on the device.
    Untouched(Error),
    /// The request went out and no answer came in time: the helper may still carry it out.
    Unanswered(Error),
}

impl Prefs {
    /// Connects to the helper listening on `socket` ([`AxServer::socket`]).
    pub fn connect(socket: &Path) -> Result<Prefs> {
        let stream = UnixStream::connect(socket).map_err(|e| service(format!("connecting to the helper: {e}")))?;
        stream.set_write_timeout(Some(WRITE_WITHIN)).ok();
        Ok(Prefs { stream })
    }

    /// What the device's `defaults` would print for `args`, answered by the helper through
    /// CFPreferences in one round trip within `within`: [`Defaults::Stock`] for a form it leaves to
    /// the device's own `defaults`. A connection whose helper has gone (it closed its end) is
    /// [`PrefsError::Untouched`] before anything is sent. After an error the connection is done.
    pub fn defaults(&mut self, args: &[String], within: Duration) -> std::result::Result<Defaults, PrefsError> {
        let untouched = |m: String| PrefsError::Untouched(service(m));
        if self.closed() {
            return Err(untouched("the helper closed its end of the connection".into()));
        }
        let frame = ios_ax::encode_frame(&ios_ax::defaults_request(args)).map_err(|e| PrefsError::Untouched(Error::Invalid(e)))?;
        // A failed write leaves at most part of a frame, which the helper never acts on.
        self.stream.write_all(&frame).map_err(|e| untouched(format!("sending to the helper: {e}")))?;
        self.stream.set_read_timeout(Some(within.max(Duration::from_millis(1)))).ok();
        let body = read_frame(&mut self.stream).map_err(|e| {
            self.stream.shutdown(std::net::Shutdown::Both).ok();
            PrefsError::Unanswered(service(read_error(&e, within)))
        })?;
        ios_ax::parse_defaults(&body).map_err(untouched)
    }

    /// The main display as it is now, `None` where the device doesn't say. After an error the
    /// connection is done.
    pub fn screen(&mut self, within: Duration) -> Result<Option<ios_ax::LiveScreen>> {
        if self.closed() {
            return Err(service("the helper closed its end of the connection".into()));
        }
        let frame = ios_ax::encode_frame(&ios_ax::screen_request()).map_err(Error::Invalid)?;
        self.stream.write_all(&frame).map_err(|e| service(format!("sending to the helper: {e}")))?;
        self.stream.set_read_timeout(Some(within.max(Duration::from_millis(1)))).ok();
        let body = read_frame(&mut self.stream).map_err(|e| {
            self.stream.shutdown(std::net::Shutdown::Both).ok();
            service(read_error(&e, within))
        })?;
        ios_ax::parse_screen(&body).map_err(service)
    }

    /// Whether the connection can't carry a request: the helper closed its end (it exited), or
    /// bytes nobody asked for wait on it. Only a read that would block says it can (one that
    /// reads a stray byte has spoiled a connection that was already spoiled).
    fn closed(&self) -> bool {
        if self.stream.set_nonblocking(true).is_err() {
            return true;
        }
        let idle = matches!((&self.stream).read(&mut [0u8; 1]), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock);
        self.stream.set_nonblocking(false).is_err() || !idle
    }
}

/// The helper's trigger stream; dropping it closes the stream and joins its reader.
pub struct Triggers {
    stream: UnixStream,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Triggers {
    fn drop(&mut self) {
        self.stream.shutdown(std::net::Shutdown::Both).ok();
        if let Some(t) = self.thread.take() {
            t.join().ok();
        }
    }
}

/// One frame's body: a refused length is `InvalidData`.
fn read_frame(stream: &mut UnixStream) -> std::io::Result<Vec<u8>> {
    let mut header = [0u8; 4];
    stream.read_exact(&mut header)?;
    let len = ios_ax::frame_len(header).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body)?;
    Ok(body)
}

impl Drop for AxServer {
    fn drop(&mut self) {
        self.stop();
    }
}

impl AxServer {
    /// Stops the helper, as dropping the server does: closes its stdin (it exits at EOF), waits up
    /// to `END_WITHIN` for it to go, and kills it if it hasn't; then removes its socket and, after
    /// an assert, puts the switches back and lets go of the marker. Every request after it fails.
    /// For a caller that shares the server (`Arc<Mutex<AxServer>>`) and replaces it in place: the
    /// old helper is gone, and its marker with it, before the new one starts. A second stop does
    /// nothing.
    pub fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        // An assert asks first whether something turned automation mode off during it, and takes
        // the marker over from the helper. A reporter sends nothing and runs no setter.
        let turned_off = self.automation.mode == AutomationMode::Assert && {
            let answer = if self.broken.is_none() {
                self.request_raw(&ios_automation::stop_request(), Duration::ZERO)
                    .ok()
                    .and_then(|b| ios_automation::parse_answer(&b).ok())
                    .map(|a| a.turned_off)
            } else {
                None
            };
            self.turned_off_at_stop(answer)
        };
        drop(self.stdin.take());
        self.stream.shutdown(std::net::Shutdown::Both).ok();
        let gone = matches!(self.exited.recv_timeout(END_WITHIN), Err(mpsc::RecvTimeoutError::Disconnected) | Ok(()));
        if !gone && let Some(pid) = self.pid.filter(|&p| p > 0) {
            crate::procs::signal(pid, libc::SIGKILL).ok();
            // Its exit is what may reset the switches; wait for it before the setter runs.
            self.exited.recv_timeout(END_WITHIN).ok();
        }
        std::fs::remove_file(&self.socket).ok();
        self.restore_automation(turned_off);
        self.broken.get_or_insert_with(|| "the helper was stopped".into());
    }
}

impl AxServer {
    /// Whether something turned automation mode off during this assert
    /// ([`ios_automation::turned_off_at_stop`]): the helper's `answer`, or without one (a broken
    /// connection), what it recorded in the marker and what the device says now while the helper
    /// still runs. Without that, the setter would write the prior switches over the helper's own
    /// restore of both off and leave automation mode on with no runner.
    fn turned_off_at_stop(&mut self, answer: Option<bool>) -> bool {
        let running = matches!(self.exited.try_recv(), Err(mpsc::TryRecvError::Empty));
        let a = &mut self.automation;
        let Some((path, token)) = a.marker.as_ref() else { return answer.unwrap_or(false) };
        let text = locked(path, || Ok(std::fs::read_to_string(path).ok())).ok().flatten();
        let now = match (answer, a.restorer.as_mut()) {
            (None, Some(read)) if running => read(None).ok(),
            _ => None,
        };
        ios_automation::turned_off_at_stop(answer, text.as_deref(), token, now)
    }

    /// An assert's stop, once the helper is gone: puts the switches back
    /// ([`ios_automation::restore_target`]), retrying once, then removes the marker, or releases
    /// it when they aren't back (the next start undoes it). A reporter does nothing.
    fn restore_automation(&mut self, turned_off: bool) {
        let a = &mut self.automation;
        if a.mode != AutomationMode::Assert {
            return;
        }
        let Some(prior) = a.prior else { return };
        let target = ios_automation::restore_target(prior, turned_off);
        let mut restored = false;
        if let Some(set) = a.restorer.as_mut() {
            for attempt in 0..2 {
                if attempt > 0 {
                    std::thread::sleep(RETRY_AFTER);
                }
                restored = set(Some(target)).is_ok_and(|left| left == target);
                if restored {
                    break;
                }
            }
        }
        if let Some((marker, token)) = a.marker.take() {
            finish(&marker, &token, restored);
        }
    }
}

/// The restorer for `device`: the helper `program` run as the one-shot setter. It reopens the
/// device by its set and UDID, so the server stays `Send`.
fn setter(device: &Device, program: &Path) -> Result<Restorer> {
    let udid = device.udid();
    // `<set>/<UDID>/data`.
    let set = Path::new(&device.data_path()).parent().and_then(Path::parent).map(|p| p.to_string_lossy().into_owned());
    let path = program.to_str().ok_or_else(|| Error::Invalid(format!("{}: not UTF-8", program.display())))?.to_string();
    Ok(Box::new(move |to: Option<Switches>| {
        let device = crate::Context::open(set.as_deref())?.device(&udid)?;
        let args = to.map_or_else(ios_automation::read_args, ios_automation::set_args);
        let out = device.exec_within(&path, &args, &[], SET_WITHIN)?;
        ios_automation::parse_set(&out.stdout).map_err(|e| automation_error(&e))
    }))
}

/// Where `udid`'s assert marker lives; `None` without a state directory or for a UDID that can't
/// name a file.
fn marker_path(udid: &str) -> Option<PathBuf> {
    Some(sim_core::state_dir::state_dir()?.join(MARKER_DIR).join(ios_automation::marker_name(udid)?))
}

/// The lock file beside `marker`.
fn lock_path(marker: &Path) -> PathBuf {
    let name = marker.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    marker.with_file_name(ios_automation::lock_name(&name))
}

/// Runs `f` holding `marker`'s lock file (an exclusive `flock`, which the helper takes too).
fn locked<T>(marker: &Path, f: impl FnOnce() -> Result<T>) -> Result<T> {
    if let Some(dir) = marker.parent() {
        std::fs::create_dir_all(dir).map_err(|e| automation_error(&format!("creating {}: {e}", dir.display())))?;
    }
    let lock = lock_path(marker);
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock)
        .map_err(|e| automation_error(&format!("opening {}: {e}", lock.display())))?;
    file.lock().map_err(|e| automation_error(&format!("locking {}: {e}", lock.display())))?;
    // Closing the file releases the lock.
    f()
}

/// Each claim's token is unique in this process.
static NEXT_TOKEN: AtomicU32 = AtomicU32::new(1);

/// This process: its pid and start time.
fn owner() -> (u32, u64) {
    let pid = std::process::id();
    (pid, i32::try_from(pid).ok().and_then(crate::procs::usage).map_or(0, |u| u.start_ns))
}

/// Whether `pid` is a running process that started at `start_ns`: a pid reused by a later process,
/// or one this user can't inspect (simee runs as this user), isn't the owner.
fn alive(pid: u32, start_ns: u64) -> bool {
    let Ok(pid) = i32::try_from(pid) else { return false };
    pid > 0 && crate::procs::usage(pid).is_some_and(|u| u.start_ns == start_ns)
}

/// Before a start: undoes the marker of a simee process that is gone, or that released it (its
/// prior switches go back, then the marker), drops one that can't be read, and refuses an assert
/// while a live process holds one. A reporting start that can't undo it carries on and leaves the
/// marker. All of it holds the marker's lock.
pub(crate) fn recover(path: &Path, udid: &str, mode: AutomationMode, restorer: &mut Restorer) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    locked(path, || recover_locked(path, udid, mode, restorer))
}

fn recover_locked(path: &Path, udid: &str, mode: AutomationMode, restorer: &mut Restorer) -> Result<()> {
    let text = std::fs::read_to_string(path).ok();
    match ios_automation::found(text.as_deref(), alive) {
        Found::None => Ok(()),
        Found::Unreadable(_) => {
            std::fs::remove_file(path).ok();
            Ok(())
        }
        Found::Held { owner_pid } if mode == AutomationMode::Assert => {
            Err(automation_error(&ios_automation::held_message(udid, owner_pid)))
        }
        Found::Held { .. } => Ok(()),
        Found::Recover(prior) => match restorer(Some(prior)) {
            Ok(left) if left == prior => {
                std::fs::remove_file(path).ok();
                Ok(())
            }
            Ok(left) if mode == AutomationMode::Assert => {
                Err(automation_error(&format!("undoing a crashed assert left the switches at {left:?}, not {prior:?}")))
            }
            Err(e) if mode == AutomationMode::Assert => Err(e),
            _ => Ok(()),
        },
    }
}

/// Creates the assert's marker under its lock; one already there (another start won the race) is
/// the refusal.
fn claim(path: &Path, marker: &Marker, udid: &str) -> Result<()> {
    locked(path, || {
        if path.exists() {
            let owner = std::fs::read_to_string(path).ok().and_then(|t| Marker::from_json(&t).ok()).map_or(0, |m| m.owner_pid);
            return Err(automation_error(&ios_automation::held_message(udid, owner)));
        }
        write_marker(path, marker)
    })
}

/// Writes `marker` whole: to a temporary file beside it, then renamed into place.
fn write_marker(path: &Path, marker: &Marker) -> Result<()> {
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let write = || -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(marker.to_json().as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    };
    write().map_err(|e| {
        std::fs::remove_file(&tmp).ok();
        automation_error(&format!("writing {}: {e}", path.display()))
    })
}

/// An assert's end, under the marker's lock: removes the marker when the switches are back
/// (`restored`), or releases it when they aren't (the next start undoes it), but only while it
/// still holds `token` (a helper that restored at its stdin's EOF may have removed it, and a later
/// claim may have written its own).
fn finish(path: &Path, token: &str, restored: bool) {
    locked(path, || {
        let ours = std::fs::read_to_string(path).ok().and_then(|t| Marker::from_json(&t).ok()).filter(|m| m.token == token);
        match ours {
            Some(_) if restored => std::fs::remove_file(path).map_err(|e| automation_error(&e.to_string())),
            Some(m) => write_marker(path, &m.released()),
            None => Ok(()),
        }
    })
    .ok();
}

/// A failed undo of a stale marker, as an automation refusal: the setter's own errors (a device
/// that can't be reopened, an exec that failed or timed out) are kept as they are only when they
/// are already of the automation kind, so a caller that gives way to automation errors gives way
/// to these too, and none of them reads as `busy` (no holder will let the marker go).
fn undo_refused(e: Error) -> Error {
    match e {
        Error::Service { op: "automation", .. } => e,
        e => automation_error(&format!("undoing a stale marker: {e}")),
    }
}

fn automation_error(message: &str) -> Error {
    Error::Service { op: "automation", message: message.to_string() }
}

/// Reads the screen once: starts the helper, observes, stops it. A caller that observes often
/// keeps an [`AxServer`].
pub fn observe(device: &Device, program: &Path) -> Result<Observation> {
    AxServer::start(device, program)?.observe()
}

fn service(message: String) -> Error {
    Error::Service { op: "observe", message }
}

fn read_error(e: &std::io::Error, within: Duration) -> String {
    match e.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => format!("the helper didn't answer in {}s", within.as_secs()),
        std::io::ErrorKind::UnexpectedEof => "the helper closed the connection (it exited)".into(),
        _ => format!("reading the helper: {e}"),
    }
}

/// A fresh socket path for one helper: in the temp directory when that fits `sun_path`, else `/tmp`.
pub(crate) fn socket_path() -> Result<PathBuf> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let name = format!("simee-ax-{}-{}.sock", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    let path = [std::env::temp_dir(), PathBuf::from("/tmp")]
        .into_iter()
        .map(|dir| dir.join(&name))
        .find(|p| p.as_os_str().len() < SUN_PATH)
        .ok_or_else(|| Error::Invalid(format!("no socket path for {name} fits {SUN_PATH} bytes")))?;
    std::fs::remove_file(&path).ok();
    Ok(path)
}

/// The device's running shell (SpringBoard, or another platform's: `ios_ax::SHELLS`), as its pid and
/// bundle id, from its process tree.
fn shell(udid: &str) -> Option<(i32, &'static str)> {
    let root = crate::procs::launchd_sim(udid)?;
    crate::procs::tree(root).into_iter().find_map(|pid| Some((pid, ios_ax::shell_of_process(crate::procs::proc(pid)?.name())?)))
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;

    use super::*;

    const IPHONE_17: Screen = Screen { scale: 3.0, width_px: 1206, height_px: 2622 };

    /// A stand-in helper: says `ready`, then answers each frame on `socket` with `answer(request)`;
    /// exits (closing its stdout) once its stdin reaches EOF.
    fn stand_in(answer: fn(&serde_json::Value) -> String) -> (AxServer, std::thread::JoinHandle<Vec<serde_json::Value>>) {
        let socket = socket_path().expect("path");
        let listener = UnixListener::bind(&socket).expect("bind");
        let (in_r, in_w) = std::io::pipe().expect("pipe");
        let (out_r, mut out_w) = std::io::pipe().expect("pipe");
        let helper = std::thread::spawn(move || {
            out_w.write_all(b"ready\n").expect("ready");
            let (mut conn, _) = listener.accept().expect("accept");
            let mut seen = Vec::new();
            let mut header = [0u8; 4];
            while conn.read_exact(&mut header).is_ok() {
                let mut body = vec![0; ios_ax::frame_len(header).expect("len")];
                conn.read_exact(&mut body).expect("body");
                let req: serde_json::Value = serde_json::from_slice(&body).expect("json");
                let reply = answer(&req);
                seen.push(req);
                if conn.write_all(&ios_ax::encode_frame(reply.as_bytes()).expect("frame")).is_err() {
                    break;
                }
            }
            // The client hung up; wait for EOF on stdin, as the helper does, then exit.
            let mut rest = Vec::new();
            let mut in_r = in_r;
            in_r.read_to_end(&mut rest).ok();
            drop(out_w);
            seen
        });
        let server = AxServer::from_parts(None, in_w, out_r, socket, None, IPHONE_17).expect("connects");
        (server, helper)
    }

    #[test]
    fn observe_sends_one_frame_and_parses_the_answer() {
        let (mut server, helper) = stand_in(|req| match req["op"].as_str() {
            Some("ping") => r#"{"t":"pong"}"#.into(),
            _ => r#"{"t":"observe","v":1,"ms":3,"processes":[{"pid":9,"bundle":"a.b","role":"app","tree":
                {"class":"App","type":1,"children":[{"class":"UIWindow","type":2,"frame":[0,0,402,874],"children":
                [{"class":"B","type":9,"label":"OK","frame":[10,20,30,40]}]}]}}]}"#
                .into(),
        });
        server.ping().expect("pong");
        let o = server.observe().expect("observation");
        assert_eq!(o.windows.len(), 1);
        let ok = &o.windows[0].root.children[0];
        assert_eq!((ok.label.as_deref(), ok.bounds.map(|b| (b.x, b.y, b.width, b.height))), (Some("OK"), Some((30, 60, 90, 120))));
        let socket = server.socket.clone();
        drop(server);
        let seen = helper.join().expect("helper");
        assert_eq!(seen[1]["op"], "observe");
        assert_eq!(seen[1]["wait_ms"], ios_ax::DEFAULT_WAIT_MS);
        assert!(!socket.exists(), "the socket is removed");
    }

    /// A stand-in helper's socket for [`Prefs`]: one connection, each frame answered by `answer`
    /// (`None`: no answer, the connection held open until the client hangs up).
    fn prefs_stand_in(answer: fn(&serde_json::Value) -> Option<String>) -> (PathBuf, std::thread::JoinHandle<Vec<serde_json::Value>>) {
        let socket = socket_path().expect("path");
        let listener = UnixListener::bind(&socket).expect("bind");
        let helper = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept");
            let mut seen = Vec::new();
            let mut header = [0u8; 4];
            while conn.read_exact(&mut header).is_ok() {
                let mut body = vec![0; ios_ax::frame_len(header).expect("len")];
                conn.read_exact(&mut body).expect("body");
                let req: serde_json::Value = serde_json::from_slice(&body).expect("json");
                let reply = answer(&req);
                seen.push(req);
                match reply {
                    Some(r) if conn.write_all(&ios_ax::encode_frame(r.as_bytes()).expect("frame")).is_ok() => {}
                    Some(_) => break,
                    None => {}
                }
            }
            seen
        });
        (socket, helper)
    }

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn defaults_is_one_round_trip_on_a_connection_of_its_own() {
        let (socket, helper) = prefs_stand_in(|req| match req["argv"][0].as_str() {
            Some("read") => Some(r#"{"t":"defaults","out":"1\n","err":""}"#.into()),
            Some("import") => Some(r#"{"t":"defaults","stock":true,"why":"not a form the helper answers"}"#.into()),
            _ => Some(r#"{"t":"error","code":"bad_request","message":"unknown op"}"#.into()),
        });
        let mut prefs = Prefs::connect(&socket).expect("connect");
        let within = Duration::from_secs(5);
        let read = prefs.defaults(&args(&["read", "com.apple.Accessibility", "InvertColorsEnabled"]), within).expect("read");
        assert_eq!(read, Defaults::Printed { out: "1\n".into(), err: String::new() });
        let other = prefs.defaults(&args(&["import", "a", "b"]), within).expect("answered");
        assert_eq!(other, Defaults::Stock("not a form the helper answers".into()));
        // A refusal changed nothing: the caller may run the stock tool.
        assert!(matches!(prefs.defaults(&args(&["write", "d", "k", "-string", "v"]), within), Err(PrefsError::Untouched(_))));
        drop(prefs);
        let seen = helper.join().expect("helper");
        std::fs::remove_file(&socket).ok();
        assert_eq!(seen[0]["op"], "defaults");
        assert_eq!(seen[0]["argv"], serde_json::json!(["read", "com.apple.Accessibility", "InvertColorsEnabled"]));
    }

    #[test]
    fn an_unanswered_defaults_is_bounded_and_says_it_went_out() {
        let (socket, helper) = prefs_stand_in(|_| None);
        let mut prefs = Prefs::connect(&socket).expect("connect");
        let t = std::time::Instant::now();
        let e = prefs.defaults(&args(&["write", "d", "k", "-string", "v"]), Duration::from_millis(200));
        assert!(matches!(e, Err(PrefsError::Unanswered(_))), "{e:?}");
        assert!(t.elapsed() < Duration::from_secs(3), "bounded by the budget, not the observe slack: {:?}", t.elapsed());
        drop(prefs);
        assert_eq!(helper.join().expect("helper").len(), 1, "it went out");
        std::fs::remove_file(&socket).ok();
    }

    #[test]
    fn a_defaults_on_a_connection_the_helper_closed_sends_nothing() {
        let socket = socket_path().expect("path");
        let listener = UnixListener::bind(&socket).expect("bind");
        let mut prefs = Prefs::connect(&socket).expect("connect");
        drop(listener.accept().expect("accept"));
        drop(listener);
        let e = prefs.defaults(&args(&["write", "d", "k", "-string", "v"]), Duration::from_secs(1));
        assert!(matches!(e, Err(PrefsError::Untouched(_))), "{e:?}");
        std::fs::remove_file(&socket).ok();
    }

    #[test]
    fn a_timed_out_answer_breaks_the_connection_and_is_never_read_as_the_next() {
        let (mut server, helper) = stand_in(|req| match req["op"].as_str() {
            Some("ping") => {
                // Later than the client waits.
                std::thread::sleep(Duration::from_millis(500));
                r#"{"t":"pong"}"#.into()
            }
            _ => r#"{"t":"observe","v":1,"ms":1,"processes":[]}"#.into(),
        });
        server.set_wait(Duration::ZERO);
        server.slack = Duration::from_millis(100);
        match server.ping() {
            Err(Error::Service { message, .. }) => assert!(message.contains("didn't answer"), "{message}"),
            other => panic!("{other:?}"),
        }
        // Give the late pong time to arrive: it must not be taken for the observation's answer.
        std::thread::sleep(Duration::from_millis(600));
        match server.observe() {
            Err(Error::Service { message, .. }) => assert!(message.contains("broke earlier"), "{message}"),
            other => panic!("{other:?}"),
        }
        drop(server);
        let seen = helper.join().expect("helper");
        assert_eq!(seen.len(), 1, "the observation was never sent: {seen:?}");
    }

    #[test]
    fn a_bad_body_keeps_the_connection_and_a_short_read_breaks_it() {
        let (mut server, helper) = stand_in(|_| "x".repeat(8));
        // A body that isn't JSON leaves the stream in step: the next request is still sent.
        assert!(server.ping().is_err());
        assert!(server.broken.is_none());
        server.stream.shutdown(std::net::Shutdown::Read).ok();
        assert!(server.ping().is_err());
        assert!(server.broken.is_some());
        assert!(matches!(server.ping(), Err(Error::Service { message, .. }) if message.contains("broke earlier")));
        drop(server);
        helper.join().expect("helper");
    }

    #[test]
    fn a_refusal_is_an_error() {
        let (mut server, helper) = stand_in(|_| r#"{"t":"error","code":"bad_request","message":"unknown op"}"#.into());
        match server.observe() {
            Err(Error::Service { op: "observe", message }) => assert!(message.contains("unknown op"), "{message}"),
            other => panic!("{other:?}"),
        }
        drop(server);
        helper.join().expect("helper");
    }

    #[test]
    fn a_helper_missing_an_api_is_unavailable() {
        let socket = socket_path().expect("path");
        let (_in_r, in_w) = std::io::pipe().expect("pipe");
        let out: &[u8] = b"unavailable: XCTAccessibilityFramework userTestingSnapshotForElement:options:error:\n";
        match AxServer::from_parts(None, in_w, out, socket, None, IPHONE_17) {
            Err(Error::Unavailable(what)) => assert!(what.contains("XCTAccessibilityFramework"), "{what}"),
            other => panic!("{:?}", other.err()),
        }
    }

    // ---- Automation mode (#2120) ----

    const OFF: Switches = Switches { automation: false, app_accessibility: false };
    const ON: Switches = Switches { automation: true, app_accessibility: true };

    /// A stand-in helper that answers `automation` as a device whose switches were off, `settle`
    /// with automation mode on, and `observe` with it on.
    fn automation_device(req: &serde_json::Value) -> String {
        match req["op"].as_str() {
            Some("automation") => serde_json::json!({
                "t": "automation", "automation": req["assert"] == true, "app_accessibility": req["assert"] == true,
                "prior_automation": false, "prior_app_accessibility": false,
            })
            .to_string(),
            Some("settle") => r#"{"t":"settle","automation":true,"apps":1,"idle":1,"animations_done":1,"ms":2}"#.into(),
            _ => r#"{"t":"observe","v":1,"ms":1,"automation":true,"processes":[]}"#.into(),
        }
    }

    /// A restorer that records what it was asked to set and leaves it (or fails, `ok` false); a
    /// read says automation mode is on.
    fn recording(ok: bool) -> (Restorer, std::sync::Arc<std::sync::Mutex<Vec<Switches>>>) {
        recording_reads(ok, ON)
    }

    /// [`recording`], whose reads answer `now`.
    fn recording_reads(ok: bool, now: Switches) -> (Restorer, std::sync::Arc<std::sync::Mutex<Vec<Switches>>>) {
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = asked.clone();
        let restorer: Restorer = Box::new(move |to| {
            let Some(to) = to else { return Ok(now) };
            seen.lock().expect("lock").push(to);
            if ok { Ok(to) } else { Err(automation_error("the device is gone")) }
        });
        (restorer, asked)
    }

    /// A fresh marker path in its own directory, removed with it.
    struct TempMarker(PathBuf);
    impl TempMarker {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("simee-axauto-{}-{tag}", std::process::id()));
            std::fs::remove_dir_all(&dir).ok();
            TempMarker(dir.join(MARKER_DIR).join("AB-CD.json"))
        }
    }
    impl Drop for TempMarker {
        fn drop(&mut self) {
            if let Some(dir) = self.0.parent().and_then(Path::parent) {
                std::fs::remove_dir_all(dir).ok();
            }
        }
    }

    #[test]
    fn reporting_reads_the_switches_and_a_plain_reader_restores_nothing() {
        let (mut server, helper) = stand_in(automation_device);
        let (restorer, asked) = recording(true);
        server.begin_automation(AutomationMode::Report, None, restorer).expect("reads");
        assert_eq!((server.automation_mode(), server.automation()), (AutomationMode::Report, Some(false)));
        assert_eq!(server.observe().expect("observes").automation, Some(true));
        assert_eq!(server.automation(), Some(true));
        drop(server);
        let seen = helper.join().expect("helper");
        assert_eq!((seen[0]["op"].as_str(), seen[0]["assert"].as_bool()), (Some("automation"), Some(false)));
        assert!(asked.lock().expect("lock").is_empty(), "a helper that only read changes nothing by exiting");
    }

    #[test]
    fn a_reporter_never_writes_the_switches_even_after_its_helper_observed() {
        let (mut server, helper) = stand_in(automation_device);
        let (restorer, asked) = recording(true);
        server.begin_automation(AutomationMode::Report, None, restorer).expect("reads");
        // Settling with automation mode on (a runner turned it on) created the helper's observer.
        assert!(server.settle(Duration::from_millis(10)).expect("settles").automation);
        drop(server);
        let seen = helper.join().expect("helper");
        assert!(asked.lock().expect("lock").is_empty(), "the value it last read may be stale: another client owns it");
        assert!(!seen.iter().any(|r| r["stop"] == true), "a reporter's drop asks nothing");
    }

    #[test]
    fn a_reporter_turned_asserting_claims_the_device_and_puts_the_switches_back() {
        let marker = TempMarker::new("upgrade");
        let (mut server, helper) = stand_in(automation_device);
        let (restorer, asked) = recording(true);
        server.begin_automation(AutomationMode::Report, None, restorer).expect("reads");
        assert_eq!(server.automation_mode(), AutomationMode::Report);
        server.assert_automation_at(Some(marker.0.clone())).expect("asserts");
        assert_eq!((server.automation_mode(), server.automation()), (AutomationMode::Assert, Some(true)));
        assert!(marker.0.exists(), "claimed");
        // Asserting again changes nothing.
        server.assert_automation_at(Some(marker.0.clone())).expect("already asserts");
        drop(server);
        let seen = helper.join().expect("helper");
        let asserts = seen.iter().filter(|r| r["assert"] == true).count();
        assert_eq!(asserts, 1, "one assert request");
        assert_eq!(*asked.lock().expect("lock"), [OFF], "the switches as they were before the assert");
        assert!(!marker.0.exists(), "released");
    }

    #[test]
    fn a_turn_to_assert_refuses_a_live_holder_before_asking_the_helper() {
        let marker = TempMarker::new("held-first");
        let me = owner();
        // Another claim of a live process (this one, another token): a holder's marker.
        let held = Marker { udid: "AB-CD".into(), owner_pid: me.0, owner_start_ns: me.1, token: "h".into(), prior: ON, turned_off: false };
        claim(&marker.0, &held, "AB-CD").expect("claims");
        let (mut server, helper) = stand_in(automation_device);
        let (restorer, asked) = recording(true);
        server.begin_automation(AutomationMode::Report, None, restorer).expect("reads");
        let refused = server.assert_automation_at(Some(marker.0.clone()));
        assert!(matches!(&refused, Err(Error::Service { message, .. }) if message.starts_with("busy: ")), "{refused:?}");
        assert_eq!(server.automation_mode(), AutomationMode::Report);
        drop(server);
        let seen = helper.join().expect("helper");
        // Only `begin_automation`'s read: the held marker answered before the helper was asked,
        // so a prior read while the holder's switches are on never happens.
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert!(asked.lock().expect("lock").is_empty());
        let left = Marker::from_json(&std::fs::read_to_string(&marker.0).expect("marker")).expect("reads");
        assert_eq!(left, held, "the holder's marker is left as it was");
    }

    #[test]
    fn a_turn_to_assert_undoes_a_stale_marker_and_asserts() {
        let marker = TempMarker::new("stale-first");
        // Its owner is gone (simee and helper both killed): no one will ever remove it.
        let gone =
            Marker { udid: "AB-CD".into(), owner_pid: i32::MAX as u32, owner_start_ns: 1, token: "x".into(), prior: ON, turned_off: false };
        claim(&marker.0, &gone, "AB-CD").expect("writes");
        let (mut server, helper) = stand_in(automation_device);
        let (restorer, asked) = recording(true);
        server.begin_automation(AutomationMode::Report, None, restorer).expect("reads");
        server.assert_automation_at(Some(marker.0.clone())).expect("the stale marker gave way");
        assert_eq!(server.automation_mode(), AutomationMode::Assert);
        assert_eq!(*asked.lock().expect("lock"), [ON], "the gone owner's prior put back first");
        drop(server);
        helper.join().expect("helper");
        assert_eq!(*asked.lock().expect("lock"), [ON, OFF], "then this assert's own prior at its stop");
        assert!(!marker.0.exists());
    }

    #[test]
    fn a_stale_marker_that_cant_be_undone_is_refused_but_not_busy() {
        let marker = TempMarker::new("stale-stuck");
        let gone =
            Marker { udid: "AB-CD".into(), owner_pid: i32::MAX as u32, owner_start_ns: 1, token: "x".into(), prior: ON, turned_off: false };
        claim(&marker.0, &gone, "AB-CD").expect("writes");
        let (mut server, helper) = stand_in(automation_device);
        let (restorer, _) = recording(false);
        server.begin_automation(AutomationMode::Report, None, restorer).expect("reads");
        match server.assert_automation_at(Some(marker.0.clone())) {
            // Not `busy`: no holder will ever let it go, so a caller shouldn't wait for one.
            Err(Error::Service { op: "automation", message }) => assert!(!message.starts_with("busy: "), "{message}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(server.automation_mode(), AutomationMode::Report);
        drop(server);
        helper.join().expect("helper");
        assert!(marker.0.exists(), "left for the next start that can undo it");
    }

    #[test]
    fn a_stale_marker_whose_undo_fails_otherwise_is_an_automation_refusal_not_busy() {
        let failures: [fn() -> Error; 4] = [
            || Error::NotFound("AB-CD".into()),
            || Error::Invalid("pipe: broken".into()),
            || Error::TimedOut { op: "exec", after: Duration::from_secs(10) },
            || Error::Unusable("no runtime root".into()),
        ];
        for (n, failure) in failures.into_iter().enumerate() {
            let marker = TempMarker::new(&format!("stale-undo-{n}"));
            let gone = Marker {
                udid: "AB-CD".into(),
                owner_pid: i32::MAX as u32,
                owner_start_ns: 1,
                token: "x".into(),
                prior: ON,
                turned_off: false,
            };
            claim(&marker.0, &gone, "AB-CD").expect("writes");
            let (mut server, helper) = stand_in(automation_device);
            let restorer: Restorer = Box::new(move |to| match to {
                None => Ok(ON),
                Some(_) => Err(failure()),
            });
            server.begin_automation(AutomationMode::Report, None, restorer).expect("reads");
            match server.assert_automation_at(Some(marker.0.clone())) {
                Err(Error::Service { op: "automation", message }) => {
                    assert!(!message.starts_with("busy: "), "{message}");
                    assert!(message.starts_with("undoing a stale marker: "), "{message}");
                }
                other => panic!("{n}: {other:?}"),
            }
            assert_eq!(server.automation_mode(), AutomationMode::Report);
            drop(server);
            helper.join().expect("helper");
            assert!(marker.0.exists(), "left for the next start that can undo it");
        }
    }

    #[test]
    fn an_assert_without_a_state_directory_says_so_by_its_kind() {
        let (mut server, helper) = stand_in(automation_device);
        server.begin_automation(AutomationMode::Report, None, recording(true).0).expect("reads");
        let refused = server.assert_automation_at(None).expect_err("no marker path");
        assert!(needs_state_dir(&refused), "{refused:?}");
        assert!(!needs_state_dir(&Error::Invalid("thread: no".into())));
        assert!(!needs_state_dir(&automation_error(NO_STATE_DIR)), "another kind with the same words");
        drop(server);
        helper.join().expect("helper");
    }

    #[test]
    fn a_stopped_assert_lets_go_so_its_replacement_in_place_asserts_without_busy() {
        let marker = TempMarker::new("replace");
        let (old, first) = stand_in(automation_device);
        let (restorer, asked) = recording(true);
        let shared = std::sync::Arc::new(std::sync::Mutex::new(old));
        let mut server = shared.lock().expect("lock");
        server.begin_automation(AutomationMode::Assert, Some(marker.0.clone()), restorer).expect("asserts");
        // A sibling helper of this same process can't assert while the first holds the marker: the
        // refusal a restart that started a second helper beside the first ran into.
        let (mut sibling, third) = stand_in(automation_device);
        let refused = sibling.begin_automation(AutomationMode::Assert, Some(marker.0.clone()), recording(true).0);
        assert!(matches!(&refused, Err(Error::Service { message, .. }) if message.starts_with("busy: ")), "{refused:?}");
        drop(sibling);
        third.join().expect("sibling");
        // Stopped in place: the switches go back and the marker goes, before anything new starts.
        server.stop();
        server.stop();
        assert!(!marker.0.exists(), "let go");
        assert_eq!(*asked.lock().expect("lock"), [OFF], "restored once");
        assert!(server.ping().is_err(), "a stopped server answers nothing");
        first.join().expect("first");
        // Its replacement in the same slot asserts, and dropping the stopped one does nothing more.
        let (new, second) = stand_in(automation_device);
        *server = new;
        assert_eq!(*asked.lock().expect("lock"), [OFF]);
        let (restorer, _) = recording(true);
        server.begin_automation(AutomationMode::Assert, Some(marker.0.clone()), restorer).expect("no busy against itself");
        assert!(marker.0.exists());
        drop(server);
        drop(shared);
        second.join().expect("second");
        assert!(!marker.0.exists());
    }

    /// A stand-in helper on a device whose automation mode a runner's session had on when the
    /// assert started; the session ended during the assert.
    fn runner_device(req: &serde_json::Value) -> String {
        match req["op"].as_str() {
            Some("automation") => serde_json::json!({
                "t": "automation", "automation": true, "app_accessibility": true,
                "prior_automation": true, "prior_app_accessibility": true, "turned_off": req["stop"] == true,
            })
            .to_string(),
            _ => r#"{"t":"observe","v":1,"ms":1,"automation":true,"processes":[]}"#.into(),
        }
    }

    #[test]
    fn an_assert_that_outlived_a_runners_session_restores_both_off() {
        let marker = TempMarker::new("runner");
        let (mut server, helper) = stand_in(runner_device);
        let (restorer, asked) = recording(true);
        server.begin_automation(AutomationMode::Assert, Some(marker.0.clone()), restorer).expect("asserts");
        drop(server);
        let seen = helper.join().expect("helper");
        assert_eq!(seen.last().map(|r| r["stop"].clone()), Some(serde_json::json!(true)), "the drop asks first");
        assert_eq!(*asked.lock().expect("lock"), [OFF], "not the prior on: the runner is gone");
        assert!(!marker.0.exists());
    }

    /// A stand-in helper on a device a runner's session had on when the assert started, whose stop
    /// request never gets an answer: the connection broke first.
    fn broken_after(marker: &TempMarker, now: Switches, record: bool) -> Vec<Switches> {
        let (mut server, helper) = stand_in(runner_device);
        let (restorer, asked) = recording_reads(true, now);
        server.begin_automation(AutomationMode::Assert, Some(marker.0.clone()), restorer).expect("asserts");
        if record {
            // The helper recorded the runner's end in the marker when it turned automation mode on
            // again.
            let m = Marker::from_json(&std::fs::read_to_string(&marker.0).expect("marker")).expect("reads");
            write_marker(&marker.0, &Marker { turned_off: true, ..m }).expect("records");
        }
        server.break_connection();
        drop(server);
        let seen = helper.join().expect("helper");
        assert!(!seen.iter().any(|r| r["stop"] == true), "nothing sent on a broken connection");
        asked.lock().expect("lock").clone()
    }

    #[test]
    fn a_broken_connection_still_restores_both_off_after_a_runners_end() {
        // The helper reasserted and recorded it: both off, not the prior on.
        let marker = TempMarker::new("broken-recorded");
        assert_eq!(broken_after(&marker, ON, true), [OFF]);
        assert!(!marker.0.exists());
        // The session ended after the last reassert: automation mode reads off now.
        let marker = TempMarker::new("broken-off-now");
        assert_eq!(broken_after(&marker, OFF, false), [OFF]);
        // Neither: the session is still on, and keeps its on.
        let marker = TempMarker::new("broken-on");
        assert_eq!(broken_after(&marker, ON, false), [ON]);
    }

    #[test]
    fn a_recorded_turn_off_is_recovered_as_both_off() {
        let marker = TempMarker::new("recovered-off");
        let gone =
            Marker { udid: "AB-CD".into(), owner_pid: i32::MAX as u32, owner_start_ns: 1, token: "x".into(), prior: ON, turned_off: true };
        claim(&marker.0, &gone, "AB-CD").expect("writes");
        let (mut next, asked) = recording(true);
        recover(&marker.0, "AB-CD", AutomationMode::Assert, &mut next).expect("recovers");
        assert_eq!(*asked.lock().expect("lock"), [OFF]);
        assert!(!marker.0.exists());
    }

    #[test]
    fn a_refused_assert_releases_its_claim_and_restores_nothing() {
        let marker = TempMarker::new("refused");
        let (mut server, helper) = stand_in(|req| match (req["op"].as_str(), req["assert"] == true) {
            (Some("automation"), true) => r#"{"t":"error","code":"unavailable","message":"_AXSSetAutomationEnabled"}"#.into(),
            _ => automation_device(req),
        });
        let (restorer, asked) = recording(true);
        match server.begin_automation(AutomationMode::Assert, Some(marker.0.clone()), restorer) {
            Err(Error::Service { op: "automation", message }) => assert!(message.contains("_AXSSetAutomationEnabled"), "{message}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(server.automation_mode(), AutomationMode::Report);
        assert!(!marker.0.exists(), "no marker left to hold the device busy");
        drop(server);
        helper.join().expect("helper");
        assert!(asked.lock().expect("lock").is_empty());
    }

    #[test]
    fn an_end_removes_or_releases_only_its_own_marker() {
        let marker = TempMarker::new("token");
        let me = owner();
        let mine = Marker { udid: "AB-CD".into(), owner_pid: me.0, owner_start_ns: me.1, token: "a".into(), prior: OFF, turned_off: false };
        claim(&marker.0, &mine, "AB-CD").expect("claims");
        // A second claim is refused under the lock.
        assert!(claim(&marker.0, &mine, "AB-CD").is_err());
        // Another claim's token: left alone.
        finish(&marker.0, "b", true);
        assert!(marker.0.exists());
        finish(&marker.0, "a", false);
        let released = Marker::from_json(&std::fs::read_to_string(&marker.0).expect("marker")).expect("reads");
        assert_eq!(released, mine.released());
        finish(&marker.0, "a", true);
        assert!(!marker.0.exists());
    }

    #[test]
    fn a_marker_whose_pid_was_reused_is_undone() {
        let marker = TempMarker::new("reused");
        let me = owner();
        // This process's pid, but a start time it doesn't have: the owner was an earlier process.
        let stale = Marker {
            udid: "AB-CD".into(),
            owner_pid: me.0,
            owner_start_ns: me.1.wrapping_add(1),
            token: "x".into(),
            prior: ON,
            turned_off: false,
        };
        claim(&marker.0, &stale, "AB-CD").expect("writes");
        let (mut next, asked) = recording(true);
        recover(&marker.0, "AB-CD", AutomationMode::Assert, &mut next).expect("not busy");
        assert_eq!(*asked.lock().expect("lock"), [ON]);
        assert!(!marker.0.exists());
    }

    #[test]
    fn an_assert_claims_the_device_turns_it_on_and_restores_the_prior_switches() {
        let marker = TempMarker::new("assert");
        let (mut server, helper) = stand_in(automation_device);
        let (restorer, asked) = recording(true);
        server.begin_automation(AutomationMode::Assert, Some(marker.0.clone()), restorer).expect("asserts");
        assert_eq!((server.automation_mode(), server.automation()), (AutomationMode::Assert, Some(true)));
        let held = Marker::from_json(&std::fs::read_to_string(&marker.0).expect("marker")).expect("reads");
        assert_eq!((held.owner_pid, held.owner_start_ns, held.prior), (owner().0, owner().1, OFF));
        assert!(held.owner_start_ns > 0 && !held.token.is_empty());
        // While it's held, this process (or any live one) can't assert it again.
        let (mut again, _) = recording(true);
        match recover(&marker.0, "AB-CD", AutomationMode::Assert, &mut again) {
            Err(Error::Service { op: "automation", message }) => assert!(message.starts_with("busy: "), "{message}"),
            other => panic!("{other:?}"),
        }
        recover(&marker.0, "AB-CD", AutomationMode::Report, &mut again).expect("a reporter coexists");
        drop(server);
        let seen = helper.join().expect("helper");
        let ops: Vec<_> = seen.iter().filter(|r| r["op"] == "automation").map(|r| (r["assert"].clone(), r["stop"].clone())).collect();
        let (t, f, null) = (serde_json::json!(true), serde_json::json!(false), serde_json::Value::Null);
        assert_eq!(ops, [(f, null.clone()), (t.clone(), null.clone()), (null, t)], "read, claim, assert; stop first on drop");
        assert_eq!(seen[1]["marker"].as_str(), marker.0.to_str(), "the helper is handed its marker");
        assert_eq!(*asked.lock().expect("lock"), [OFF]);
        assert!(!marker.0.exists(), "the marker goes once the switches are back");
    }

    #[test]
    fn an_assert_whose_restore_failed_retries_then_releases_its_marker() {
        let marker = TempMarker::new("failed");
        let (mut server, helper) = stand_in(automation_device);
        let (restorer, tried) = recording(false);
        server.begin_automation(AutomationMode::Assert, Some(marker.0.clone()), restorer).expect("asserts");
        drop(server);
        helper.join().expect("helper");
        assert_eq!(*tried.lock().expect("lock"), [OFF, OFF], "retried once");
        // Released, not held by this live (long-lived) process: the next start, an assert in this
        // same process included, undoes it instead of answering busy.
        let left = Marker::from_json(&std::fs::read_to_string(&marker.0).expect("marker")).expect("reads");
        assert_eq!(left.owner_pid, 0);
        let (mut next, asked) = recording(true);
        recover(&marker.0, "AB-CD", AutomationMode::Assert, &mut next).expect("recovers");
        assert_eq!(*asked.lock().expect("lock"), [OFF]);
        assert!(!marker.0.exists());
    }

    #[test]
    fn a_failed_recovery_refuses_an_assert_and_lets_a_reporter_carry_on() {
        let marker = TempMarker::new("recovery");
        std::fs::create_dir_all(marker.0.parent().expect("dir")).expect("dir");
        let gone =
            Marker { udid: "AB-CD".into(), owner_pid: i32::MAX as u32, owner_start_ns: 1, token: "x".into(), prior: ON, turned_off: false };
        std::fs::write(&marker.0, gone.to_json()).expect("write");
        let (mut failing, _) = recording(false);
        assert!(recover(&marker.0, "AB-CD", AutomationMode::Assert, &mut failing).is_err());
        recover(&marker.0, "AB-CD", AutomationMode::Report, &mut failing).expect("carries on");
        assert!(marker.0.exists(), "kept for a start that can undo it");
        std::fs::write(&marker.0, "{").expect("write");
        recover(&marker.0, "AB-CD", AutomationMode::Assert, &mut failing).expect("an unreadable marker is dropped");
        assert!(!marker.0.exists());
    }

    #[test]
    fn an_assert_without_a_state_directory_is_refused_and_an_old_runtime_reports_nothing() {
        let (mut server, helper) = stand_in(automation_device);
        let (restorer, _) = recording(true);
        match server.begin_automation(AutomationMode::Assert, None, restorer) {
            Err(Error::Invalid(message)) => assert!(message.contains("SIMEE_STATE_DIR"), "{message}"),
            other => panic!("{other:?}"),
        }
        drop(server);
        helper.join().expect("helper");
        let (mut server, helper) = stand_in(|req| match req["op"].as_str() {
            Some("automation") => r#"{"t":"error","code":"unavailable","message":"_AXSAutomationEnabled"}"#.into(),
            _ => r#"{"t":"observe","v":1,"ms":1,"processes":[]}"#.into(),
        });
        let (restorer, asked) = recording(true);
        // Reporting on a runtime that can't say: nothing reported, nothing restored.
        server.begin_automation(AutomationMode::Report, None, restorer).expect("carries on");
        assert_eq!(server.automation(), None);
        drop(server);
        helper.join().expect("helper");
        assert!(asked.lock().expect("lock").is_empty());
    }

    #[test]
    fn socket_paths_fit_sun_path_and_differ() {
        let (a, b) = (socket_path().expect("a"), socket_path().expect("b"));
        assert_ne!(a, b);
        assert!(a.as_os_str().len() < SUN_PATH);
    }

    #[test]
    fn the_helper_looks_up_what_it_needs_and_reads_the_way_the_spikes_found() {
        for symbol in ["_AXUIElementCreateAppElementWithPid", "AXUIElementGetPid", "_AXSApplicationAccessibilitySetEnabled"] {
            assert!(AXSERVER_SOURCE.contains(&format!("dlsym(RTLD_DEFAULT, \"{symbol}\")")), "{symbol} is looked up by name");
        }
        for needed in [
            "initForRemoteAccess",
            "userTestingSnapshotForElement:options:error:",
            "XCTElementSnapshotRequest",
            "statesForPredicate:withDescriptor:error:",
            "focusedApps",
        ] {
            assert!(AXSERVER_SOURCE.contains(needed), "{needed}");
        }
        // Preferences go through public CFPreferences, in the domain `defaults` uses, and don't
        // wait behind a read (#2744).
        for needed in ["CFPreferencesCopyValue(", "CFPreferencesCopyMultiple(", "CFPreferencesSetValue(", "kCFPreferencesAnyHost"] {
            assert!(AXSERVER_SOURCE.contains(needed), "{needed}");
        }
        assert!(!AXSERVER_SOURCE.contains("CFPreferencesCopyAppValue"), "an app value falls back to the global domain; defaults doesn't");
        // An -array element stock would parse as a plist goes to stock; a -bool of 1 or 0 too (stock
        // refuses it); a change cfprefsd didn't take puts the prior value back and isn't stock's.
        assert!(AXSERVER_SOURCE.contains("NSPropertyListSerialization propertyListWithData:data"));
        assert!(!AXSERVER_SOURCE.contains(r#"[l isEqual:@"1"]"#) && !AXSERVER_SOURCE.contains(r#"[l isEqual:@"0"]"#));
        assert!(!AXSERVER_SOURCE.contains("stock(@\"cfprefsd refused"), "a refused change never falls back to stock");
        // Retried while a process's accessibility server loads.
        assert!(AXSERVER_SOURCE.contains("c == -25215 || c == -25218"));
        assert!(AXSERVER_ENTITLEMENTS.contains("com.apple.runningboard.process-state"));
        // Watching creates the pid-0 AXObserver (#2119), looked up by name like the rest; reading
        // alone doesn't (an observer resets the accessibility switches when its process exits).
        for symbol in ["AXObserverCreate", "AXObserverAddNotification", "AXUIElementPerformAction", "_AXSAutomationEnabled"] {
            assert!(AXSERVER_SOURCE.contains(&format!("dlsym(RTLD_DEFAULT, \"{symbol}\")")), "{symbol} is looked up by name");
        }
        let observe = AXSERVER_SOURCE.split("static NSDictionary *observe(").nth(1).and_then(|s| s.split("\n}\n").next()).expect("observe");
        assert!(!observe.contains("startObserving"), "a plain read creates no observer");
        // It turns automation mode on only to assert it (#2120), to put an assert back, and as the
        // one-shot setter; never to settle. Settle answers aren't triggers.
        let sets: Vec<&str> = AXSERVER_SOURCE.match_indices("SetAutomationEnabled(").map(|(i, _)| &AXSERVER_SOURCE[..i]).collect();
        for before in &sets {
            let func = before.rsplit("\nstatic ").next().expect("in a function");
            assert!(
                ["void reassert(", "int setSwitches(", "void restore("].iter().any(|f| func.starts_with(f)),
                "automation mode is set outside an assert: {}",
                func.lines().next().unwrap_or_default()
            );
        }
        assert!(sets.len() >= 3, "assert, restore and the setter each set it");
        let settle = AXSERVER_SOURCE.split("static NSDictionary *settle(").nth(1).and_then(|s| s.split("\n}\n").next()).expect("settle");
        assert!(!settle.contains("SetAutomationEnabled(1)"));
        assert!(AXSERVER_SOURCE.contains("dlsym(RTLD_DEFAULT, \"_AXSSetAutomationEnabled\")"));
        assert!(AXSERVER_SOURCE.contains("@\"RunLoopIsIdle\"") && AXSERVER_SOURCE.contains("@\"AnimationsNonActive\""));
        // 1025 is too noisy to watch; the rest of spike S2's set is.
        let notes = AXSERVER_SOURCE.split("static const int NOTES[] = {").nth(1).and_then(|s| s.split('}').next()).expect("NOTES");
        let notes: Vec<u32> = notes.split(',').map(|n| n.trim().parse().expect("number")).collect();
        assert_eq!(notes, watch::IOS_NOTIFICATIONS);
        // An announcement (#3048) is observed too, but as an event with its text, never a trigger.
        assert!(!watch::IOS_NOTIFICATIONS.contains(&watch::IOS_ANNOUNCEMENT));
        assert!(AXSERVER_SOURCE.contains(&format!("NOTE_ANNOUNCEMENT = {}", watch::IOS_ANNOUNCEMENT)));
        assert!(AXSERVER_SOURCE.contains("ObserverAdd(observer, systemWide, NOTE_ANNOUNCEMENT, NULL)"));
        assert!(AXSERVER_SOURCE.contains(r#"@"t": @"event", @"type": @"announcement""#));
    }
}
