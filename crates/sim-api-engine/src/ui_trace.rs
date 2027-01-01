//! `ui_updates` on iOS, source `trace`: SwiftUI's dependency graph (AttributeGraph) traces its own
//! updates for a window, and `sim_trace::agtrace` reads the file into per-view body counts.
//!
//! Tracing has to be asked for from inside the app, so `launch {ui_trace: true}` inserts a small
//! library (`native/uitrace.c`, built on first use for the device's simulator SDK). It does nothing
//! until asked. A simulator app's files are the host's, so the two talk through files in
//! `$TMPDIR/simee-uitrace/` of the app: this side renames `<pid>.cmd` into place (`start`, `stop`),
//! the library answers in `<pid>.ack`, and between the two AttributeGraph writes
//! `<pid>-NNNN.ag-trace`. At `stop` the library also writes `<pid>.modules`, the types the app's own
//! images declare with their modules ([`agtrace::Modules`]), before it answers: the rows then say
//! whose each view is (#737). A library built before that writes none, and the rows are as before.
//! [`Control`] is this side of that, and has no device in it: the tests run it against a thread
//! that plays the library.
//!
//! The window is the trace's own: it begins when the app starts tracing and ends when it stops, on
//! the app's clock, so the wait for an answer is not part of what is measured.
//!
//! One window at a time per app: every connection runs on its own thread, and a second window's
//! `start` would take the first's trace for an orphan and stop it. [`Control::open`] refuses the
//! second instead of making it wait, because a window lasts up to [`MAX_SECONDS`] and its caller is
//! better told now than held for minutes. The MCP server and the desktop each run this in their own
//! process, so a window also holds a file lock on `<pid>.window` in the shared directory; the
//! kernel drops it when its holder exits, so it can't go stale. The file itself stays (removing it
//! would let a third opener lock a new file while a second still waits on the old one) until
//! [`Control::sweep`] finds its process gone.

use std::collections::BTreeSet;
use std::fs::{self, TryLockError};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::perf::store::Store;
use sim_core::platform::Platform;
use sim_core::signpost;
use sim_trace::agtrace::{self, Modules, Summary};

use crate::perf::RawTrace;

/// The library's source.
pub const HELPER_SOURCE: &str = include_str!("../native/uitrace.c");
/// Its name in the build cache and in a process's `DYLD_INSERT_LIBRARIES`.
pub const HELPER_NAME: &str = "uitrace";
/// The directory under an app's `TMPDIR` the library and this side share.
pub const DIR: &str = "simee-uitrace";
/// The protocol the library's `<pid>.ready` names.
const PROTOCOL: &str = "1";

/// How long the app may take to answer `start`: it answers on its main thread, between its own work.
pub const START_TIMEOUT: Duration = Duration::from_secs(5);
/// How long it may take to answer `stop`, which also writes every subgraph's snapshot (5 ms for the
/// sample app, 9 ms for Settings).
pub const STOP_TIMEOUT: Duration = Duration::from_secs(15);

/// The window when `duration_s` isn't given, and the longest one.
pub const DEFAULT_SECONDS: f64 = 5.0;
pub const MAX_SECONDS: f64 = 300.0;
/// How many nodes a result lists when `top` isn't given.
pub const DEFAULT_TOP: usize = 50;

/// Passes that begin within this of a frame's first pass are that frame's (a list's cells are
/// view graphs of their own, each with a pass in the same frame).
const FRAME_GAP_S: f64 = 0.008;

/// What the measurement can't see, whatever the app: until `ui_symbols::fill` looks the views up
/// in the app's symbols (#734), no source locations.
const TRACE_LIMITS: &[&str] = &[crate::ui_symbols::NO_LOCATIONS];

/// What a window's rows say about modules: the app's tracer listed its types, or it didn't.
fn module_limit(summary: &Summary) -> &'static str {
    if summary.modules {
        "modules: the app's own views carry their module (`app: true`), every other view is a framework's (`app: false`); module is null except on the SwiftUI row of a name the app and SwiftUI both declare (module \"SwiftUI\"); such a name is two rows where the app's body returns a type only the app declares, else one row, the app's; so is a framework's nested type the trace names like one of the app's (SwiftUI's `TabItem.RootView` is `RootView`), its module null; a type declared in an `extension` is listed as `Inner`, not `Outer.Inner`"
    } else {
        "names carry no module: types of one name (an app's and SwiftUI's own) are one row; launch the app again with ui_trace for a tracer that lists the app's modules"
    }
}

/// Why `frames` is called a count of commits until a device check says otherwise (#736).
const COMMITS_LIMIT: &str = "commits may exceed displayed frames: a transaction committed off the main thread or with nothing to draw is counted too (a host check saw 72 commits/s on a 60 Hz display); not yet checked on a device (#736)";

/// What a window's limits say about skips, causes and frames: they depend on how it was asked.
fn detail_limits(summary: &Summary, commits: Option<&[f64]>) -> Vec<&'static str> {
    let mut limits = Vec::new();
    limits.push(if summary.skips.is_some() {
        "skips: parent evaluations that wrote no new input for a child that existed (SwiftUI counts none of its own); a child whose body ran for another reason, observation say, still has them"
    } else {
        "skips: not asked for: pass skips: true (trace level 3) for the parent evaluations that left a child's input unchanged"
    });
    limits.push(if summary.skips.is_some() {
        "causes: classes, read from the type of the input written: a dynamic property (an `_External` input: `@State`, `@StateObject` or `@ObservedObject`, which the trace writes alike) with its attribute id, `@self` (any other input, with the parent whose evaluation wrote it), observation; not property names: the trace has none; source `instruments` names them. `cause` counts each update's own (`initial`: its first evaluation; `unknown`: a node made before the trace)"
    } else {
        "causes: not asked for: pass causes: true (trace level 3); source `instruments` also reports them"
    });
    if commits.is_some() {
        limits.push(
            "frames: counts commits, the app's Core Animation `Commit` signposts in the trace's span (`log stream --signpost` in the device), not frames the display showed; `per_frame` has one entry per commit that followed a pass, and a pass belongs to the commit that follows it",
        );
        limits.push(COMMITS_LIMIT);
    } else {
        limits.push(
            "frames: null: the trace has update passes, not the frames the app drew, and `per_frame` groups passes that begin within 8 ms of each other; the app's Core Animation `Commit` signposts, from a `log stream --signpost` in the device around the window, fill it when the stream runs",
        );
    }
    limits
}

/// What a window says about UIKit (#741): its views aren't graph nodes, so they are never counted,
/// and how much of the window SwiftUI's graph took is the one measure of the rest. Said for every
/// window, since every iOS and tvOS app hosts SwiftUI in UIKit. The share is wall time and the rest
/// includes idle: an app that is all SwiftUI spends about 1 % of a window in its graph too, so a
/// small share is never taken for a UIKit screen.
fn uikit_limit(summary: &Summary, window_ms: f64) -> String {
    let lead = if summary.updates == 0 { "no SwiftUI view body ran in the window, and " } else { "" };
    let share = if window_ms > 0.0 {
        format!(
            "SwiftUI's graph took {:.1} ms of the {:.0} ms window ({:.1} %), wall time (the trace has no thread ids); \
             the rest is UIKit, Core Animation, the app's own code and idle time, which the trace doesn't tell apart",
            summary.graph_ms,
            window_ms,
            (summary.graph_ms / window_ms * 100.0).min(100.0)
        )
    } else {
        "the trace spans no time, so SwiftUI's share of the window is unknown".to_owned()
    };
    format!("UIKit: {lead}UIKit views, their layout and drawing are not counted (only SwiftUI bodies are graph nodes); {share}")
}

/// `duration_s`: a window in seconds within `(0, MAX_SECONDS]`.
pub fn window(p: &Value) -> Result<Duration, String> {
    let seconds = match p.get("duration_s") {
        None | Some(Value::Null) => DEFAULT_SECONDS,
        Some(v) => v.as_f64().ok_or("duration_s must be a number of seconds")?,
    };
    if !(seconds > 0.0 && seconds <= MAX_SECONDS) {
        return Err(format!("duration_s must be more than 0 and at most {MAX_SECONDS} (it is {seconds})"));
    }
    Ok(Duration::from_secs_f64(seconds))
}

/// `top`: how many nodes to list.
pub fn top(p: &Value) -> Result<usize, String> {
    match p.get("top") {
        None | Some(Value::Null) => Ok(DEFAULT_TOP),
        Some(v) => {
            v.as_u64().and_then(|n| usize::try_from(n).ok()).filter(|n| *n > 0).ok_or_else(|| "top must be a positive integer".to_owned())
        }
    }
}

/// The trace level a request asks for: `skips` or `causes` (both read from the level 3 events,
/// which cost about 2.7 times the bytes of level 1) true: [`agtrace::LEVEL_DETAIL`], else 1.
pub fn level(p: &Value) -> Result<u32, String> {
    let mut detail = false;
    for key in ["skips", "causes"] {
        match p.get(key) {
            None | Some(Value::Null) => {}
            Some(v) => detail |= v.as_bool().ok_or_else(|| format!("{key} must be true or false"))?,
        }
    }
    Ok(if detail { agtrace::LEVEL_DETAIL } else { 1 })
}

/// The directory an app whose `TMPDIR` is `tmpdir` shares with this side.
pub fn dir(tmpdir: &str) -> PathBuf {
    Path::new(tmpdir).join(DIR)
}

/// This side of the files one traced process shares with it.
#[derive(Clone, Debug)]
pub struct Control {
    dir: PathBuf,
    pid: i32,
}

impl Control {
    pub fn new(dir: impl Into<PathBuf>, pid: i32) -> Self {
        Self { dir: dir.into(), pid }
    }

    fn file(&self, suffix: &str) -> PathBuf {
        self.dir.join(format!("{}{suffix}", self.pid))
    }

    /// The traced process.
    pub fn pid(&self) -> i32 {
        self.pid
    }

    /// Whether the process loaded the library (it wrote `<pid>.ready`), and speaks this protocol.
    pub fn ready(&self) -> Result<bool, String> {
        match fs::read_to_string(self.file(".ready")) {
            Ok(text) if text.trim() == PROTOCOL => Ok(true),
            Ok(text) => Err(format!(
                "the app's tracer speaks protocol {} and this simee speaks {PROTOCOL}: launch the app again with ui_trace",
                text.trim()
            )),
            Err(_) => Ok(false),
        }
    }

    /// Opens the one window on the process, or says another is open, in this server or in another
    /// process (the lock on `<pid>.window`). The window closes when the returned guard is dropped.
    pub fn open(&self) -> Result<Window, String> {
        let key = (self.dir.clone(), self.pid);
        let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
        if !open.insert(key.clone()) {
            return Err(format!("a ui_updates window is already open on this app (pid {}): ask again when it ends", self.pid));
        }
        let path = self.file(".window");
        let lock = fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).and_then(|file| match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e),
        });
        match lock {
            Ok(Some(lock)) => Ok(Window { key, _lock: lock }),
            Ok(None) => {
                open.remove(&key);
                Err(format!(
                    "a ui_updates window is already open on this app (pid {}) in another simee process: ask again when it ends",
                    self.pid
                ))
            }
            Err(e) => {
                open.remove(&key);
                Err(format!("{}: {e}", path.display()))
            }
        }
    }

    /// Sends one command and waits for its answer. An answer to another command (a late answer to
    /// an earlier `stop` that timed out) is not this one's, and is passed over.
    fn send(&self, command: &str, timeout: Duration) -> Result<(), String> {
        let (cmd, ack, staged) = (self.file(".cmd"), self.file(".ack"), self.file(".cmd.new"));
        let _ = fs::remove_file(&ack);
        fs::write(&staged, format!("{command}\n"))
            .and_then(|()| fs::rename(&staged, &cmd))
            .map_err(|e| format!("{}: {e}", cmd.display()))?;
        let began = Instant::now();
        loop {
            // Only this command's answer is removed: another one stays, so an answer written over it
            // between the read and a removal isn't lost.
            if let Ok(answer) = fs::read_to_string(&ack)
                && let Some(answer) = answer.trim().strip_prefix(command).map(str::trim)
            {
                let _ = fs::remove_file(&ack);
                return match answer {
                    "ok" => Ok(()),
                    why => Err(why.strip_prefix("error: ").unwrap_or(why).to_owned()),
                };
            }
            if began.elapsed() >= timeout {
                // A `stop` stays: the app stops tracing (~175 KB/s) once its main thread is free. A
                // `start` is replaced by a `stop`: it may have been renamed over a `stop` an earlier
                // window left pending, and the app may take it late; either way, with no window
                // open, the app must end up not tracing (a `stop` it needn't have answers
                // `not tracing`).
                let left = "; a `stop` is left, so it stops tracing once it is free";
                if command != "stop" {
                    let _ = fs::write(&staged, "stop\n").and_then(|()| fs::rename(&staged, &cmd));
                }
                return Err(format!(
                    "the app didn't answer `{command}` within {} s: its main thread is busy, or it has exited{left}",
                    timeout.as_secs_f64()
                ));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The traces of this process in the directory, oldest name first.
    fn traces(&self) -> Vec<PathBuf> {
        let prefix = format!("{}-", self.pid);
        let mut found: Vec<PathBuf> = fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".ag-trace")))
            .collect();
        found.sort();
        found
    }

    /// Starts a trace at AttributeGraph's trace `level` (1, or [`agtrace::LEVEL_DETAIL`] for the
    /// events skips and causes are read from). A trace left running by a window that never ended
    /// (its caller went away, or its `stop` timed out) is stopped first, and traces left behind are
    /// removed. Only a caller holding the process's [`Window`] may call it: then no window of this
    /// server owns that trace. An app launched with an older library has no levels: it answers
    /// `unknown command`, and the caller is told to launch it again.
    pub fn start_at(&self, level: u32) -> Result<(), String> {
        let command = if level <= 1 { "start".to_owned() } else { format!("start {level}") };
        match self.send(&command, START_TIMEOUT) {
            Err(why) if why == "unknown command" && level > 1 => {
                Err("the app's tracer predates trace levels (no skips or causes): launch the app again with ui_trace".to_owned())
            }
            Err(why) if why == "already tracing" => {
                self.send("stop", STOP_TIMEOUT)?;
                for stale in self.traces() {
                    let _ = fs::remove_file(stale);
                }
                self.send(&command, START_TIMEOUT)
            }
            other => {
                // Not the one just started: AttributeGraph numbers a new file past the old ones.
                let mut old = self.traces();
                old.pop();
                for stale in old {
                    let _ = fs::remove_file(stale);
                }
                other
            }
        }
    }

    /// Stops the trace and returns its file.
    pub fn stop(&self) -> Result<PathBuf, String> {
        self.send("stop", STOP_TIMEOUT)?;
        self.traces().pop().ok_or_else(|| format!("the app stopped tracing and left no trace in {}", self.dir.display()))
    }

    /// The module list the library wrote at the last `stop`, which is then removed: `None` when it
    /// wrote none (an older library) or one this side can't read.
    pub fn modules(&self) -> Option<Modules> {
        let path = self.file(".modules");
        let text = fs::read_to_string(&path).ok();
        let _ = fs::remove_file(&path);
        text.as_deref().and_then(Modules::parse)
    }

    /// Removes what processes that are gone left in the directory (`alive` says which pids run).
    pub fn sweep(&self, alive: impl Fn(i32) -> bool) {
        for entry in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let digits: String = name.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(pid) = digits.parse::<i32>()
                && pid != self.pid
                && !alive(pid)
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// The (directory, pid) pairs a window is open on, in this server.
static OPEN: Mutex<BTreeSet<(PathBuf, i32)>> = Mutex::new(BTreeSet::new());

/// One open window on a process ([`Control::open`]); dropping it closes the window and releases
/// its lock on `<pid>.window`.
#[derive(Debug)]
pub struct Window {
    key: (PathBuf, i32),
    _lock: fs::File,
}

impl Drop for Window {
    fn drop(&mut self) {
        // Unlock before the file closes: flock belongs to the open file description, so a child
        // another thread forked and hasn't exec'd yet would keep it (#749). Done first, so a thread
        // that sees the `OPEN` key gone also finds the lock free.
        let _ = self._lock.unlock();
        OPEN.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.key);
    }
}

/// Traces the process for `window` and reads the trace, which is then removed or, with `keep`,
/// handed back to be kept with the window's record (renamed `kept-<pid>-….ag-trace` first, so the
/// next window's [`Control::start_at`] doesn't take it for a stale trace of its own). `wait` sleeps:
/// the caller's, so a test doesn't. A second window on the same process, while this one is open,
/// is refused.
#[cfg(any(test, feature = "testing"))]
pub fn measure(
    control: &Control,
    window: Duration,
    keep: bool,
    wait: impl FnOnce(Duration),
) -> Result<(Summary, Option<RawTrace>), String> {
    measure_at(control, 1, window, keep, wait)
}

/// [`measure`] at a trace `level` ([`Control::start_at`]).
#[cfg(any(test, feature = "testing"))]
pub fn measure_at(
    control: &Control,
    level: u32,
    window: Duration,
    keep: bool,
    wait: impl FnOnce(Duration),
) -> Result<(Summary, Option<RawTrace>), String> {
    measure_around(control, level, window, keep, wait, || ()).map(|(summary, raw, ())| (summary, raw))
}

/// A trace window (`measure_at`) with `before_start` run once the window is open on the app and
/// before its trace starts: a window refused for another one open never runs it. What it returns
/// is handed back.
fn measure_around<T>(
    control: &Control,
    level: u32,
    window: Duration,
    keep: bool,
    wait: impl FnOnce(Duration),
    before_start: impl FnOnce() -> T,
) -> Result<(Summary, Option<RawTrace>, T), String> {
    let _open = control.open()?;
    let around = before_start();
    control.start_at(level)?;
    wait(window);
    let trace = control.stop()?;
    let modules = control.modules();
    let read = fs::File::open(&trace)
        .map_err(|e| e.to_string())
        .and_then(|f| agtrace::summarize_with(f, None, level, modules.as_ref()).map_err(|e| e.to_string()));
    let summary = match read {
        Ok(summary) => summary,
        Err(e) => {
            let _ = fs::remove_file(&trace);
            return Err(format!("{}: {e}", trace.display()));
        }
    };
    if !keep {
        let _ = fs::remove_file(&trace);
        return Ok((summary, None, around));
    }
    let name = trace.file_name().map_or_else(|| "trace.ag-trace".into(), |n| n.to_string_lossy().into_owned());
    let kept = trace.with_file_name(format!("kept-{name}"));
    let path = if fs::rename(&trace, &kept).is_ok() { kept } else { trace };
    Ok((summary, Some(RawTrace::new(path.clone(), path)), around))
}

/// A running in-device `log stream` (`signpost::log_args`): its output, and how to stop it.
pub struct LogStream {
    pub reader: Box<dyn Read + Send>,
    pub stop: Box<dyn FnOnce() + Send>,
}

/// How long the stream around a window may take, at each step.
#[derive(Clone, Copy, Debug)]
pub struct StreamTimes {
    /// For `log`'s first line (its `Filtering the log data` banner), the sign it is attached; the
    /// trace starts after it, since a pass is counted only against commits the stream saw.
    pub ready: Duration,
    /// Kept reading after the trace stopped, for commits still on their way (the delivery delay
    /// is unmeasured, #736).
    pub grace: Duration,
    /// For the output to end once the stream is stopped.
    pub drain: Duration,
}

impl Default for StreamTimes {
    fn default() -> Self {
        Self { ready: Duration::from_secs(5), grace: Duration::from_millis(250), drain: Duration::from_secs(5) }
    }
}

/// What a stream's reader tells the window.
enum StreamEvent {
    Ready,
    Ended,
}

/// The most signpost text a stream keeps: a window lasts up to [`MAX_SECONDS`], and a busy screen
/// (update cycles, commits and table cells) logs tens of MB in that. Lines past it are counted, not kept.
pub const MAX_KEPT_BYTES: usize = 32 << 20;

/// A stream's signpost lines: the text kept, and how many lines came after it was full.
#[derive(Debug, Default)]
pub struct Kept {
    pub text: String,
    pub dropped: u64,
}

impl Kept {
    /// Keeps `line` while the text stays within `cap` bytes; counts it otherwise.
    fn push(&mut self, line: &str, cap: usize) {
        if self.dropped == 0 && self.text.len() + line.len() <= cap {
            self.text.push_str(line);
        } else {
            self.dropped += 1;
        }
    }
}

/// A stream being read on its own thread, into the lines that may be commits.
pub struct Attached {
    lines: Arc<Mutex<Kept>>,
    events: mpsc::Receiver<StreamEvent>,
    stop: Option<Box<dyn FnOnce() + Send>>,
    /// The output ended on its own: `log` is gone, and its pid may be another process's by now,
    /// so it is never signaled after this.
    ended: bool,
}

impl Attached {
    /// Reads `stream` on a thread and waits up to `ready` for its first line. A stream that ends
    /// or says nothing first is stopped, and the window goes on without it.
    pub fn attach(stream: LogStream, ready: Duration) -> Result<Self, String> {
        Self::attach_capped(stream, ready, MAX_KEPT_BYTES)
    }

    /// [`Attached::attach`], keeping at most `cap` bytes of signpost lines ([`Kept`]).
    pub fn attach_capped(stream: LogStream, ready: Duration, cap: usize) -> Result<Self, String> {
        let LogStream { reader, stop } = stream;
        let lines = Arc::new(Mutex::new(Kept::default()));
        let (tx, events) = mpsc::channel();
        let into = lines.clone();
        let read = std::thread::Builder::new().name("ui-updates-signposts".into()).spawn(move || {
            let mut reader = BufReader::new(reader);
            let mut line = String::new();
            let mut first = true;
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if first {
                            first = false;
                            let _ = tx.send(StreamEvent::Ready);
                        }
                        // Only a signpost can be a commit; the banner and the rest aren't kept.
                        if line.contains("machTimestamp") {
                            into.lock().unwrap_or_else(PoisonError::into_inner).push(&line, cap);
                        }
                    }
                }
            }
            let _ = tx.send(StreamEvent::Ended);
        });
        let mut attached = Self { lines, events, stop: Some(stop), ended: false };
        if let Err(e) = read {
            attached.halt();
            return Err(format!("can't read `log stream`: {e}"));
        }
        match attached.events.recv_timeout(ready) {
            Ok(StreamEvent::Ready) => Ok(attached),
            Ok(StreamEvent::Ended) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                attached.ended = true;
                attached.halt();
                Err("`log stream` ended before it printed anything".into())
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                attached.halt();
                Err(format!("`log stream` printed nothing in {} s", ready.as_secs_f64()))
            }
        }
    }

    /// Notes an end the reader already reported, without waiting.
    fn note_end(&mut self) {
        while !self.ended {
            match self.events.try_recv() {
                Ok(StreamEvent::Ready) => {}
                Ok(StreamEvent::Ended) | Err(mpsc::TryRecvError::Disconnected) => self.ended = true,
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
    }

    /// Stops the stream once, unless its output has ended: then the stop is dropped unrun.
    fn halt(&mut self) {
        self.note_end();
        let stop = self.stop.take();
        if let Some(stop) = stop
            && !self.ended
        {
            stop();
        }
    }

    /// Reads on for `grace`, stops the stream, waits up to `drain` for its output to end and
    /// hands back the signpost lines it kept.
    pub fn finish(mut self, grace: Duration, drain: Duration) -> Kept {
        std::thread::sleep(grace);
        self.halt();
        let deadline = Instant::now() + drain;
        // An output still open past `drain` has given what the window needs by now.
        while !self.ended {
            match self.events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(StreamEvent::Ready) => {}
                Ok(StreamEvent::Ended) | Err(mpsc::RecvTimeoutError::Disconnected) => self.ended = true,
                Err(mpsc::RecvTimeoutError::Timeout) => break,
            }
        }
        std::mem::take(&mut *self.lines.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Drop for Attached {
    fn drop(&mut self) {
        self.halt();
    }
}

/// A window's summary, its kept trace, and its commits or why it has none.
pub type Measured = (Summary, Option<RawTrace>, Result<Vec<f64>, String>);

/// A trace window (`measure_at`) with the app's Core Animation `Commit` signposts: `open` starts
/// the device's `log stream` for process `pid` once the window is open on the app and before the
/// trace starts, and the stream is read until the trace has stopped. The commits are seconds on the trace's
/// clock (`clock` converts the stream's continuous mach ticks), or why there are none: a stream
/// that fails leaves the window as it was. A window refused for another one open never starts
/// the stream; one refused by the app (no SwiftUI) has started it, and stops it.
#[allow(clippy::too_many_arguments)]
pub fn measure_with_commits(
    control: &Control,
    level: u32,
    window: Duration,
    keep: bool,
    wait: impl FnOnce(Duration),
    pid: u32,
    clock: signpost::StreamClock,
    times: StreamTimes,
    open: impl FnOnce() -> Result<LogStream, String>,
) -> Result<Measured, String> {
    let attach = || open().and_then(|stream| Attached::attach(stream, times.ready));
    let (summary, raw, attached) = measure_around(control, level, window, keep, wait, attach)?;
    let commits = attached.map(|a| a.finish(times.grace, times.drain)).map(|kept| signpost::commits(&kept.text, Some(pid), clock));
    Ok((summary, raw, commits))
}

/// Why an app that isn't traced can't be measured, and what to do.
pub fn not_traced(app: &str) -> String {
    format!(
        "`{app}` wasn't launched with the tracer, and SwiftUI's tracing can only be started from inside the app: \
         pass relaunch: true to have ui_updates terminate the app and launch it again with the tracer (its state is reset), \
         or launch {{bundle_id: \"{app}\", ui_trace: true}} yourself (it restarts the app), then ask again"
    )
}

/// `ui_updates`' `relaunch`: an app that isn't traced is terminated and launched again with the
/// tracer, then measured (#738).
pub fn relaunch(p: &Value) -> Result<bool, String> {
    match p.get("relaunch") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err("`relaunch` must be true or false".into()),
    }
}

/// How long a relaunched app may take to load the tracer (it writes `<pid>.ready` from its
/// constructor, before `main`).
pub const RELAUNCH_READY_TIMEOUT: Duration = Duration::from_secs(15);
/// How often the relaunched app's `<pid>.ready` is looked for.
const READY_POLL: Duration = Duration::from_millis(50);

/// The device's half of a relaunch: what `ensure_traced` asks of it, in this order.
pub trait Relauncher {
    /// Terminates the running app.
    fn terminate(&mut self) -> Result<(), String>;
    /// Launches it again with the tracer inserted, answering the new pid.
    fn launch(&mut self) -> Result<i32, String>;
    /// The app's pid now, if it runs: read again once the relaunch lock is held, since another
    /// relaunch may have replaced the process meanwhile.
    fn running(&mut self) -> Option<i32>;
}

/// The lock file a relaunch holds, one per app (`dir` is in the app's own `TMPDIR`).
const RELAUNCH_LOCK: &str = "relaunch.lock";

/// Holds the app's relaunch lock (waiting for another relaunch of the same app, in this process
/// or another, to finish) until dropped, so two relaunches never kill each other's new process.
/// The directory is made, private, if the app never loaded the tracer.
fn relaunch_lock(dir: &Path) -> Result<fs::File, String> {
    use sim_core::hostfs::DirBuilderExt as _;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(RELAUNCH_LOCK);
    let file =
        fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    file.lock().map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(file)
}

/// The traced app to measure, and whether it was relaunched to get it: `control` as it is when the
/// app loaded the tracer; otherwise, with `relaunch`, the app relaunched through `device` and the
/// new process once it is ready (it shares `control`'s directory: the same app, the same
/// `TMPDIR`); otherwise the refusal, naming `relaunch: true`. `wait` sleeps between looks. The
/// app's relaunch lock is held from before the terminate until the new process is ready; a caller
/// that waited on it finds the app traced by the relaunch it waited for, and measures that.
pub fn ensure_traced(
    app: &str,
    control: Control,
    relaunch: bool,
    device: &mut dyn Relauncher,
    within: Duration,
    wait: &mut dyn FnMut(Duration),
) -> Result<(Control, bool), String> {
    match control.ready() {
        Ok(true) => return Ok((control, false)),
        Ok(false) if !relaunch => return Err(not_traced(app)),
        Err(e) if !relaunch => return Err(format!("{e}, or pass relaunch: true")),
        _ => {}
    }
    let _lock = relaunch_lock(&control.dir)?;
    if let Some(pid) = device.running().filter(|&pid| pid != control.pid) {
        let now = Control::new(control.dir.clone(), pid);
        if matches!(now.ready(), Ok(true)) {
            return Ok((now, false));
        }
    }
    device.terminate().map_err(|e| format!("`{app}` couldn't be terminated for a relaunch with the tracer: {e}"))?;
    let pid = device.launch().map_err(|e| format!("`{app}` was terminated but didn't launch again with the tracer: {e}"))?;
    let next = Control::new(control.dir.clone(), pid);
    let mut waited = Duration::ZERO;
    loop {
        if next.ready()? {
            return Ok((next, true));
        }
        if waited >= within {
            return Err(format!(
                "`{app}` was relaunched with the tracer (pid {pid}) but didn't load it within {} s: it may have exited at launch",
                within.as_secs()
            ));
        }
        wait(READY_POLL);
        waited += READY_POLL;
    }
}

/// What a result says when the app was relaunched for the window: `relaunched: true`, and in
/// `limits` that its state was reset.
pub fn mark_relaunched(result: &mut Value) {
    result["relaunched"] = Value::Bool(true);
    if let Some(limits) = result["limits"].as_array_mut() {
        limits.push(Value::String(
            "relaunched: the app wasn't traced, so ui_updates terminated it and launched it again with the tracer (relaunch: true): its state was reset and the window began right after launch, with the arguments it had and the environment the launch gives".into(),
        ));
    }
}

/// What the app's tracer said when it couldn't start, in the caller's terms.
pub fn refused(app: &str, why: &str) -> String {
    if why.contains("AttributeGraph is not loaded") {
        format!("`{app}` has no SwiftUI in its process (AttributeGraph isn't loaded), so there are no view bodies to count")
    } else {
        format!("`{app}`: {why}")
    }
}

/// The `ui_updates` result (docs/api.md's shared shape) for a summary: `source` `trace` or
/// `instruments`, `window_ms` the measured window, at most `top` nodes.
pub fn result(source: &str, app: &str, summary: &Summary, window_ms: f64, top: usize, limits: &[&str]) -> Value {
    result_with(source, app, summary, window_ms, top, limits, None)
}

/// [`result`] with the app's `Commit` signposts (seconds on the trace's clock, sorted): `frames` is
/// how many fell in the trace's span, and `per_frame` has one entry per commit that followed a pass.
/// Passes after the last commit are grouped by their own gaps, as without commits.
pub fn result_with(
    source: &str,
    app: &str,
    summary: &Summary,
    window_ms: f64,
    top: usize,
    limits: &[&str],
    commits: Option<&[f64]>,
) -> Value {
    let origin = summary.timeline.first().map_or(0.0, |p| p.t_s).min(summary.first_s.unwrap_or(f64::MAX));
    let mut frames: Vec<(f64, u32, f64)> = Vec::new();
    // The commit a group of passes is keyed by, so the passes of one frame stay together.
    let mut key: Option<usize> = None;
    for pass in &summary.timeline {
        let commit = commits.and_then(|c| signpost::next_commit(c, pass.t_s));
        let joins = match (commit, frames.last()) {
            (Some(at), Some(_)) => key == Some(at),
            (None, Some(frame)) => key.is_none() && pass.t_s - frame.0 < FRAME_GAP_S,
            (_, None) => false,
        };
        if joins && let Some(frame) = frames.last_mut() {
            frame.1 += pass.updates;
            frame.2 += pass.update_ms;
        } else {
            key = commit;
            let t = commit.and_then(|at| commits.map(|c| c[at])).unwrap_or(pass.t_s);
            frames.push((t, pass.updates, pass.update_ms));
        }
    }
    let drawn = commits.map(|c| {
        let (from, to) = (summary.first_s.unwrap_or(f64::MAX), summary.last_s.unwrap_or(f64::MIN));
        c.iter().filter(|t| **t >= from && **t <= to).count()
    });
    let round = |ms: f64| (ms * 1000.0).round() / 1000.0;
    let nodes: Vec<Value> = summary
        .views
        .iter()
        .take(top)
        .map(|v| {
            json!({
                "name": v.name, "module": v.module, "app": v.app, "file": null, "line": null,
                "updates": v.updates, "skips": v.skips, "total_ms": round(v.total_ms), "causes": v.causes,
                "cause": v.by_cause,
            })
        })
        .collect();
    json!({
        "platform": "ios",
        "framework": "swiftui",
        "source": source,
        "app": app,
        "duration_ms": window_ms.max(0.0).round() as u64,
        "exact": !summary.truncated,
        "frames": drawn,
        "passes": summary.passes,
        "updates": summary.updates,
        "skips": summary.skips,
        "update_ms": round(summary.update_ms),
        "nodes": nodes,
        "truncated": summary.views.len().saturating_sub(top),
        "per_frame": frames.iter().map(|(t, updates, ms)| json!({"t_ms": round((t - origin) * 1000.0), "updates": updates, "update_ms": round(*ms)})).collect::<Vec<_>>(),
        "record": null,
        "limits": limits,
    })
}

/// Keeps a window's `result` in the performance store (`crate::perf::keep_ui_updates`) as an iOS
/// record: `device` is the UDID, `tool` `simee` (the trace) or `xctrace`, and the window's span is
/// its `duration_ms` within the call: for the trace, ending when the call got its answer
/// (`returned`); for xctrace, which records from the call on and then saves and exports for up to
/// minutes, beginning when the call did.
pub fn keep(
    store: Result<Store, String>,
    device: &str,
    tool: &str,
    (called, returned): (i64, i64),
    raw: Option<RawTrace>,
    result: &mut Value,
) {
    let returned = returned.max(called);
    let ms = result["duration_ms"].as_i64().unwrap_or(0);
    let span = if tool == "xctrace" {
        (called, called.saturating_add(ms).min(returned))
    } else {
        (returned.saturating_sub(ms).max(called), returned)
    };
    crate::perf::keep_ui_updates(store, device, Platform::Ios, tool, span, raw, result);
}

/// The result of a trace window without signposts.
#[cfg(any(test, feature = "testing"))]
pub fn trace_result(app: &str, summary: &Summary, top: usize) -> Value {
    trace_result_with(app, summary, top, None)
}

/// `trace_result` with the app's `Commit` signposts ([`result_with`]).
pub fn trace_result_with(app: &str, summary: &Summary, top: usize, commits: Option<&[f64]>) -> Value {
    let window_ms = match (summary.first_s, summary.last_s) {
        (Some(first), Some(last)) => (last - first) * 1000.0,
        _ => 0.0,
    };
    let uikit = uikit_limit(summary, window_ms);
    let mut limits: Vec<&str> = detail_limits(summary, commits);
    limits.push(module_limit(summary));
    limits.push(&uikit);
    limits.extend_from_slice(TRACE_LIMITS);
    result_with("trace", app, summary, window_ms, top, &limits, commits)
}

/// [`trace_result_with`] for what the window's stream gave: its commits, or why it had none
/// (`frames` null, the reason in `limits`). A stream with no commits says so too: the app drew
/// nothing, or the device delivered none.
pub fn trace_result_signposts(app: &str, summary: &Summary, top: usize, commits: &Result<Vec<f64>, String>) -> Value {
    let mut result = trace_result_with(app, summary, top, commits.as_deref().ok());
    let extra = match commits {
        Ok(c) if c.is_empty() => Some(
            "frames: 0: the device's `log stream` delivered no `Commit` signpost of the app: it drew nothing in the window, or the stream didn't pass them on"
                .to_owned(),
        ),
        Ok(_) => None,
        Err(why) => Some(format!("frames: null: the device's `log stream --signpost` didn't run for the window: {why}")),
    };
    if let (Some(line), Some(limits)) = (extra, result["limits"].as_array_mut()) {
        limits.push(Value::String(line));
    }
    result
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    /// A window is an iOS `ui_updates` record of the store: `perf_records` lists it with the
    /// device, the app, the platform, the source and the tool, and `record` is its id.
    #[test]
    fn a_window_is_kept_as_an_ios_record() {
        let root = sim_core::scratch::Scratch::new("simee-uitrace-perf");
        let store = Store::new(&root);
        let summary = agtrace::summarize(std::io::Cursor::new(TRACE), None).expect("summary");
        let mut r = trace_result("dev.simee.research.updates", &summary, 3);
        let returned = sim_core::perf::store::wall_ms();
        let called = returned - 4000;
        keep(Ok(store.clone()), "UDID-1", "simee", (called, returned), None, &mut r);
        let id = r["record"].as_str().expect("a record id").to_owned();
        let mut i = result("instruments", "dev.simee.research.updates", &summary, 2000.0, 3, &[]);
        keep(Ok(store.clone()), "UDID-1", "xctrace", (called, returned), None, &mut i);
        let listed =
            crate::perf::call_in(&store, "perf_records", &json!({"kind": "ui_updates", "device": "UDID-1"}), returned, &mut |_| Ok(()))
                .expect("perf_records");
        let records = listed["records"].as_array().expect("records");
        assert_eq!(records.len(), 2);
        let m = records.iter().find(|m| m["id"] == json!(id)).expect("listed");
        assert_eq!(
            (m["kind"].clone(), m["platform"].clone(), m["app"].clone(), m["tool"].clone(), m["summary"]["source"].clone()),
            (json!("ui_updates"), json!("ios"), json!("dev.simee.research.updates"), json!("simee"), json!("trace"))
        );
        // The span is the trace's own 3,017 ms, ending when the call got its answer.
        assert_eq!((m["t0"].as_i64(), m["t1"].as_i64()), (Some(returned - 3017), Some(returned)));
        let artifact: Value = serde_json::from_slice(&fs::read(m["artifact"].as_str().expect("artifact")).expect("read")).expect("json");
        assert_eq!(artifact["record"], json!(id));
        let x = records.iter().find(|m| m["id"] == i["record"]).expect("the instruments window");
        assert_eq!((x["tool"].clone(), x["summary"]["source"].clone()), (json!("xctrace"), json!("instruments")));
        // xctrace records from the call on, and the call returns after its save and export: the
        // window's span begins when the call did.
        assert_eq!((x["t0"].as_i64(), x["t1"].as_i64()), (Some(called), Some(called + 2000)));
        // No store: the window still answers, with the reason in `limits`.
        let mut r = trace_result("a", &summary, 3);
        keep(Err("no performance store".into()), "UDID-1", "simee", (called, returned), None, &mut r);
        assert!(r["record"].is_null());
        assert!(
            r["limits"].as_array().expect("limits").last().and_then(Value::as_str).is_some_and(|l| l.ends_with("no performance store"))
        );
    }

    /// A trace the library made in the sample app (`sim_trace::agtrace`'s window fixture).
    const TRACE: &[u8] = include_bytes!("../../sim-trace/testdata/agtrace-updates-sample-window-ios27.2.ag-trace");

    /// Plays the library for `pid` in `dir`: answers command files the way `native/uitrace.c` does,
    /// and writes `TRACE` when a trace is stopped. `loaded` is whether the process has SwiftUI.
    struct FakeApp {
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<Vec<String>>>,
    }

    impl FakeApp {
        fn start(dir: &Path, pid: i32, swiftui: bool, tracing: bool) -> Self {
            Self::start_with(dir, pid, swiftui, tracing, None)
        }

        /// [`FakeApp::start`] for a library that writes `modules` as its module list at `stop`.
        fn start_with(dir: &Path, pid: i32, swiftui: bool, tracing: bool, modules: Option<&'static str>) -> Self {
            fs::create_dir_all(dir).expect("dir");
            fs::write(dir.join(format!("{pid}.ready")), "1\n").expect("ready");
            let stop = Arc::new(AtomicBool::new(false));
            let (dir, flag) = (dir.to_owned(), stop.clone());
            let thread = std::thread::spawn(move || {
                let (mut tracing, mut seen, mut number) = (tracing, Vec::new(), 0);
                while !flag.load(Ordering::Relaxed) {
                    let cmd = dir.join(format!("{pid}.cmd"));
                    let claimed = dir.join(format!("{pid}.cmd.claimed"));
                    let Ok(text) = fs::rename(&cmd, &claimed).and_then(|()| fs::read_to_string(&claimed)) else {
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    };
                    let _ = fs::remove_file(&claimed);
                    let command = text.trim().to_owned();
                    let command_name = command.split(' ').next().unwrap_or_default().to_owned();
                    let answer = match (command_name.as_str(), swiftui, tracing) {
                        (_, false, _) => "error: AttributeGraph is not loaded in this process (not a SwiftUI app)",
                        ("start", _, true) => "error: already tracing",
                        ("start", _, false) => {
                            tracing = true;
                            number += 1;
                            fs::write(dir.join(format!("{pid}-{number:04}.ag-trace")), b"").expect("trace");
                            "ok"
                        }
                        ("stop", _, false) => "error: not tracing",
                        ("stop", _, true) => {
                            tracing = false;
                            fs::write(dir.join(format!("{pid}-{:04}.ag-trace", number.max(1))), TRACE).expect("trace");
                            if let Some(modules) = modules {
                                fs::write(dir.join(format!("{pid}.modules")), modules).expect("modules");
                            }
                            "ok"
                        }
                        _ => "error: unknown command",
                    };
                    seen.push(command.clone());
                    let tmp = dir.join(format!("{pid}.ack.tmp"));
                    fs::write(&tmp, format!("{command} {answer}\n")).expect("ack");
                    fs::rename(&tmp, dir.join(format!("{pid}.ack"))).expect("ack");
                }
                seen
            });
            Self { stop, thread: Some(thread) }
        }

        /// The commands it was sent.
        fn finish(mut self) -> Vec<String> {
            self.stop.store(true, Ordering::Relaxed);
            self.thread.take().expect("thread").join().expect("fake app")
        }
    }

    fn temp(name: &str) -> sim_core::scratch::Scratch {
        sim_core::scratch::Scratch::new(&format!("simee-uitrace-test-{name}"))
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            fs::read_dir(dir).expect("dir").flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn measures_a_window_and_leaves_nothing_behind() {
        let dir = temp("window");
        let app = FakeApp::start(&dir, 41, true, false);
        let control = Control::new(&dir, 41);
        assert_eq!(control.ready(), Ok(true));
        let mut waited = None;
        let (summary, raw) = measure(&control, Duration::from_secs(3), false, |d| waited = Some(d)).expect("measured");
        assert!(raw.is_none());
        assert_eq!(waited, Some(Duration::from_secs(3)));
        assert_eq!(app.finish(), ["start", "stop"]);
        assert_eq!(summary.views.iter().find(|v| v.name == "CounterLabel").map(|v| v.updates), Some(12));
        // The command, its answer and the trace are gone; the library's own file and the (unlocked)
        // window file stay.
        assert_eq!(names(&dir), ["41.ready", "41.window"]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// With `keep`, the trace comes back to be kept with the record: moved into it, counted in its
    /// bytes and named in its summary; nothing is left in the app's directory or in the store when
    /// the store can't keep it.
    #[test]
    fn a_kept_trace_moves_into_the_record() {
        let dir = temp("keep");
        let root = temp("keep-store");
        let store = Store::new(&root);
        let app = FakeApp::start(&dir, 45, true, false);
        let control = Control::new(&dir, 45);
        let (summary, raw) = measure(&control, Duration::ZERO, true, |_| {}).expect("measured");
        assert_eq!(app.finish(), ["start", "stop"]);
        // Out of the stale-trace pattern until it is kept.
        assert_eq!(names(&dir), ["45.ready", "45.window", "kept-45-0001.ag-trace"]);
        let mut r = trace_result("dev.simee.research.updates", &summary, 3);
        let now = sim_core::perf::store::wall_ms();
        keep(Ok(store.clone()), "UDID-1", "simee", (now - 4000, now), raw, &mut r);
        assert_eq!(names(&dir), ["45.ready", "45.window"]);
        let file = PathBuf::from(r["trace_file"].as_str().expect("trace_file"));
        assert_eq!(fs::read(&file).expect("kept trace"), TRACE);
        let m = store.records().get(r["record"].as_str().expect("record")).expect("index").expect("listed");
        assert_eq!(m.summary["trace_file"], json!("ui_updates.ag-trace"));
        assert_eq!(file, store.records().dir("UDID-1", &m.id).expect("dir").join("ui_updates.ag-trace"));
        assert!(m.bytes > TRACE.len() as u64, "{} bytes", m.bytes);
        // Deleting the record deletes the trace.
        store.records().delete(&m.id).expect("delete");
        assert!(!file.exists());

        // No store: the trace is removed with the window, and `trace_file` is null.
        let app = FakeApp::start(&dir, 45, true, false);
        let (summary, raw) = measure(&control, Duration::ZERO, true, |_| {}).expect("measured");
        app.finish();
        let mut r = trace_result("a", &summary, 3);
        keep(Err("no performance store".into()), "UDID-1", "simee", (now - 4000, now), raw, &mut r);
        assert!(r["trace_file"].is_null() && r["record"].is_null());
        assert_eq!(names(&dir), ["45.ready", "45.window"]);
        // Not asked: no `trace_file` at all.
        assert!(trace_result("a", &summary, 3).get("trace_file").is_none());
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_trace_left_running_is_stopped_first() {
        let dir = temp("stale");
        fs::create_dir_all(&dir).expect("dir");
        fs::write(dir.join("42-0001.ag-trace"), b"left over").expect("stale trace");
        let app = FakeApp::start(&dir, 42, true, true);
        let control = Control::new(&dir, 42);
        measure(&control, Duration::ZERO, false, |_| {}).expect("measured");
        assert_eq!(app.finish(), ["start", "stop", "start", "stop"]);
        assert_eq!(names(&dir), ["42.ready", "42.window"]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The device half of a relaunch for the tests: records each call, and on `launch` starts a
    /// [`FakeApp`] for the new pid (or none, for an app that never loads the tracer).
    struct FakeDevice {
        dir: PathBuf,
        pid: i32,
        loads: bool,
        calls: Vec<String>,
        app: Option<FakeApp>,
        /// What `running` answers: the pid another relaunch left, or none.
        running: Option<i32>,
    }

    impl Relauncher for FakeDevice {
        fn terminate(&mut self) -> Result<(), String> {
            self.calls.push("terminate".into());
            Ok(())
        }

        fn launch(&mut self) -> Result<i32, String> {
            self.calls.push(format!("launch {}", self.pid));
            if self.loads {
                self.app = Some(FakeApp::start(&self.dir, self.pid, true, false));
            }
            Ok(self.pid)
        }

        fn running(&mut self) -> Option<i32> {
            self.running
        }
    }

    fn fake_device(dir: &Path, pid: i32, loads: bool) -> FakeDevice {
        FakeDevice { dir: dir.to_owned(), pid, loads, calls: Vec::new(), app: None, running: None }
    }

    /// Without `relaunch`, an untraced app is refused with `relaunch: true` named as the fix, and
    /// nothing is asked of the device; a traced one is measured as it is, relaunch or not.
    #[test]
    fn an_untraced_app_is_refused_naming_relaunch() {
        let dir = temp("relaunch-refused");
        fs::create_dir_all(&dir).expect("dir");
        let mut device = fake_device(&dir, 61, true);
        let e = ensure_traced("com.example.app", Control::new(&dir, 60), false, &mut device, Duration::ZERO, &mut |_| {})
            .expect_err("not traced");
        assert!(e.contains("pass relaunch: true"), "{e}");
        assert!(device.calls.is_empty());
        // An older tracer: the protocol error, with the same fix.
        fs::write(dir.join("60.ready"), "0\n").expect("ready");
        let e = ensure_traced("com.example.app", Control::new(&dir, 60), false, &mut device, Duration::ZERO, &mut |_| {})
            .expect_err("protocol");
        assert!(e.contains("protocol 0") && e.ends_with("or pass relaunch: true"), "{e}");
        // Traced already: no relaunch, even when asked.
        let app = FakeApp::start(&dir, 62, true, false);
        let (control, relaunched) =
            ensure_traced("com.example.app", Control::new(&dir, 62), true, &mut device, Duration::ZERO, &mut |_| {}).expect("traced");
        assert_eq!((control.pid(), relaunched), (62, false));
        assert!(device.calls.is_empty());
        app.finish();
        let _ = fs::remove_dir_all(&dir);
    }

    /// With `relaunch`, the app is terminated, launched again with the tracer, and the window is
    /// measured on the new process; the result says it was relaunched.
    #[test]
    fn relaunch_terminates_launches_then_measures_the_new_process() {
        let dir = temp("relaunch");
        fs::create_dir_all(&dir).expect("dir");
        let mut device = fake_device(&dir, 71, true);
        let mut waits = 0;
        let (control, relaunched) =
            ensure_traced("dev.simee.research.updates", Control::new(&dir, 70), true, &mut device, Duration::from_secs(1), &mut |_| {
                waits += 1
            })
            .expect("relaunched");
        assert_eq!(device.calls, ["terminate", "launch 71"]);
        assert_eq!((control.pid(), relaunched, waits), (71, true, 0));
        let (summary, _) = measure(&control, Duration::ZERO, false, |_| {}).expect("measured");
        assert_eq!(device.app.take().expect("launched").finish(), ["start", "stop"]);
        let mut r = trace_result("dev.simee.research.updates", &summary, 3);
        assert!(r.get("relaunched").is_none());
        mark_relaunched(&mut r);
        assert_eq!(r["relaunched"], json!(true));
        let limits = r["limits"].as_array().expect("limits");
        assert!(limits.last().and_then(Value::as_str).is_some_and(|l| l.contains("state was reset")), "{limits:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// A relaunched app that never loads the tracer is given up on after the deadline, with its
    /// pid; a launch that fails says the app was terminated.
    #[test]
    fn a_relaunch_that_never_loads_the_tracer_says_so() {
        let dir = temp("relaunch-never");
        fs::create_dir_all(&dir).expect("dir");
        let mut device = fake_device(&dir, 81, false);
        let mut waited = Duration::ZERO;
        let e =
            ensure_traced("com.example.app", Control::new(&dir, 80), true, &mut device, Duration::from_millis(200), &mut |d| waited += d)
                .expect_err("never ready");
        assert!(e.contains("pid 81") && e.contains("didn't load it"), "{e}");
        assert_eq!(device.calls, ["terminate", "launch 81"]);
        assert_eq!(waited, Duration::from_millis(200));

        struct Failing(Vec<&'static str>);
        impl Relauncher for Failing {
            fn terminate(&mut self) -> Result<(), String> {
                self.0.push("terminate");
                Ok(())
            }
            fn launch(&mut self) -> Result<i32, String> {
                self.0.push("launch");
                Err("being updated".into())
            }
            fn running(&mut self) -> Option<i32> {
                None
            }
        }
        let mut failing = Failing(Vec::new());
        let e = ensure_traced("com.example.app", Control::new(&dir, 80), true, &mut failing, Duration::ZERO, &mut |_| {})
            .expect_err("launch failed");
        assert!(e.contains("was terminated but didn't launch again") && e.ends_with("being updated"), "{e}");
        assert_eq!(failing.0, ["terminate", "launch"]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A relaunch waits on the app's relaunch lock while another holds it, and then, finding the
    /// app traced by that relaunch (a new, ready pid), measures it without terminating it again.
    #[test]
    fn a_relaunch_waits_for_another_and_measures_what_it_launched() {
        let dir = temp("relaunch-lock");
        fs::create_dir_all(&dir).expect("dir");
        let held = relaunch_lock(&dir).expect("lock");
        let (tx, rx) = mpsc::channel();
        let waiter = std::thread::spawn({
            let dir = dir.to_path_buf();
            move || {
                let mut device = fake_device(&dir, 92, true);
                device.running = Some(91);
                let got = ensure_traced("com.example.app", Control::new(&dir, 90), true, &mut device, Duration::ZERO, &mut |_| {});
                tx.send(()).expect("send");
                (got.map(|(c, r)| (c.pid(), r)), device.calls)
            }
        });
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err(), "ran while another relaunch held the lock");
        // The other relaunch's process loads the tracer, then it lets go.
        let app = FakeApp::start(&dir, 91, true, false);
        drop(held);
        let (got, calls) = waiter.join().expect("join");
        assert_eq!(got, Ok((91, false)));
        assert!(calls.is_empty(), "{calls:?}");
        app.finish();
        // A pid that isn't ready (the other relaunch failed): this one relaunches.
        let mut device = fake_device(&dir, 94, true);
        device.running = Some(93);
        let (control, relaunched) =
            ensure_traced("com.example.app", Control::new(&dir, 90), true, &mut device, Duration::ZERO, &mut |_| {}).expect("relaunched");
        assert_eq!((control.pid(), relaunched), (94, true));
        assert_eq!(device.calls, ["terminate", "launch 94"]);
        device.app.take().expect("launched").finish();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn relaunch_is_a_bool() {
        assert_eq!(relaunch(&json!({})), Ok(false));
        assert_eq!(relaunch(&json!({"relaunch": true})), Ok(true));
        assert!(relaunch(&json!({"relaunch": "yes"})).is_err());
    }

    #[test]
    fn an_app_without_the_tracer_or_without_swiftui_is_refused_with_the_fix() {
        let dir = temp("refused");
        fs::create_dir_all(&dir).expect("dir");
        let absent = Control::new(&dir, 7);
        assert_eq!(absent.ready(), Ok(false));
        assert!(not_traced("com.example.app").contains("launch {bundle_id: \"com.example.app\", ui_trace: true}"));
        assert!(not_traced("com.example.app").contains("pass relaunch: true"));
        fs::write(dir.join("7.ready"), "2\n").expect("ready");
        assert!(absent.ready().expect_err("protocol").contains("protocol 2"));

        let app = FakeApp::start(&dir, 43, false, false);
        let why = measure(&Control::new(&dir, 43), Duration::ZERO, true, |_| {}).expect_err("not SwiftUI");
        assert_eq!(why, "AttributeGraph is not loaded in this process (not a SwiftUI app)");
        assert!(refused("com.example.app", &why).contains("has no SwiftUI in its process"));
        assert_eq!(refused("a", "boom"), "`a`: boom");
        assert_eq!(app.finish(), ["start"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_app_that_never_answers_times_out_and_its_start_becomes_a_stop() {
        let dir = temp("silent");
        fs::create_dir_all(&dir).expect("dir");
        let control = Control::new(&dir, 44);
        let why = control.send("start", Duration::from_millis(30)).expect_err("no answer");
        assert!(why.contains("didn't answer `start` within 0.03 s"), "{why}");
        // Should the app take the `start` late, the `stop` behind it ends the trace.
        assert_eq!(names(&dir), ["44.cmd"]);
        assert_eq!(fs::read_to_string(dir.join("44.cmd")).expect("stop"), "stop\n");
        // An answer to something else (a late `stop`) is not taken for this command's.
        fs::write(dir.join("44.ack"), "stop ok\n").expect("ack");
        let ack = dir.join("44.ack");
        let late = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            fs::write(&ack, "stop ok\n").expect("late ack");
        });
        let why = control.send("start", Duration::from_millis(80)).expect_err("not its answer");
        late.join().expect("late");
        assert!(why.contains("didn't answer `start`"), "{why}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// A `stop` the app is too busy to answer stays, so the app stops tracing once it looks.
    #[test]
    fn a_stop_that_times_out_stays_until_the_app_takes_it() {
        let dir = temp("busy");
        fs::create_dir_all(&dir).expect("dir");
        let control = Control::new(&dir, 46);
        let why = control.send("stop", Duration::from_millis(30)).expect_err("busy");
        assert!(why.contains("didn't answer `stop` within 0.03 s") && why.contains("stops tracing once it is free"), "{why}");
        assert_eq!(fs::read_to_string(dir.join("46.cmd")).expect("stop left in place"), "stop\n");
        // The app, tracing, frees its main thread and takes the command.
        let app = FakeApp::start(&dir, 46, true, true);
        let began = Instant::now();
        while dir.join("46.cmd").exists() && began.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(app.finish(), ["stop"]);
        // The next window takes the trace it left for an old one, and measures normally.
        let app = FakeApp::start(&dir, 46, true, false);
        measure(&control, Duration::ZERO, false, |_| {}).expect("measured");
        assert_eq!(app.finish(), ["start", "stop"]);
        assert_eq!(names(&dir), ["46.ready", "46.window"]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Two callers on one app (an agent and the desktop panel): the second is refused while the
    /// first's window is open, and the first's trace is untouched.
    #[test]
    fn a_second_window_on_the_same_app_is_refused_until_the_first_ends() {
        let dir = temp("two");
        let app = FakeApp::start(&dir, 47, true, false);
        let (opened_tx, opened_rx) = std::sync::mpsc::channel();
        let (end_tx, end_rx) = std::sync::mpsc::channel::<()>();
        let first = {
            let control = Control::new(&dir, 47);
            std::thread::spawn(move || {
                measure(&control, Duration::from_secs(3), false, |_| {
                    opened_tx.send(()).expect("opened");
                    end_rx.recv().expect("end");
                })
            })
        };
        opened_rx.recv().expect("the first window opened");
        let why = measure(&Control::new(&dir, 47), Duration::ZERO, false, |_| panic!("no window")).expect_err("refused");
        assert_eq!(why, "a ui_updates window is already open on this app (pid 47): ask again when it ends");
        // Another app is not held up.
        let other = FakeApp::start(&dir, 48, true, false);
        measure(&Control::new(&dir, 48), Duration::ZERO, false, |_| {}).expect("another app");
        assert_eq!(other.finish(), ["start", "stop"]);
        end_tx.send(()).expect("end");
        let summary = first.join().expect("first").expect("the first window measured");
        assert_eq!(summary.0.views.iter().find(|v| v.name == "CounterLabel").map(|v| v.updates), Some(12));
        // Only the first window spoke to the app; once it ended, the next one may open.
        measure(&Control::new(&dir, 47), Duration::ZERO, false, |_| {}).expect("after the first");
        assert_eq!(app.finish(), ["start", "stop", "start", "stop"]);
        // A window that fails closes too: the app answers `start` with an error (no SwiftUI), at
        // once rather than after a timeout.
        let refusing = FakeApp::start(&dir, 49, false, false);
        let failing = Control::new(&dir, 49);
        let began = Instant::now();
        let why = measure(&failing, Duration::ZERO, false, |_| panic!("no window")).expect_err("refused by the app");
        assert_eq!(why, "AttributeGraph is not loaded in this process (not a SwiftUI app)");
        assert!(began.elapsed() < START_TIMEOUT, "an answer, not a timeout: {:?}", began.elapsed());
        assert_eq!(refusing.finish(), ["start"]);
        assert!(failing.open().is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    /// A `start` that times out over a `stop` an earlier window left pending puts the `stop` back,
    /// so the app still stops tracing once its main thread is free.
    #[test]
    fn a_start_that_times_out_keeps_a_pending_stop() {
        let dir = temp("pending");
        fs::create_dir_all(&dir).expect("dir");
        fs::write(dir.join("50.cmd"), "stop\n").expect("a pending stop");
        let control = Control::new(&dir, 50);
        let why = control.send("start", Duration::from_millis(30)).expect_err("busy");
        assert!(why.contains("didn't answer `start` within 0.03 s") && why.contains("stops tracing once it is free"), "{why}");
        assert_eq!(fs::read_to_string(dir.join("50.cmd")).expect("stop put back"), "stop\n");
        let _ = fs::remove_dir_all(&dir);
    }

    /// An answer that isn't this command's is left where it is: only the one that matched is
    /// removed, so an answer written over it in the meantime isn't lost.
    #[test]
    fn an_answer_to_another_command_is_left_in_place() {
        let dir = temp("other");
        fs::create_dir_all(&dir).expect("dir");
        let control = Control::new(&dir, 51);
        let ack = dir.join("51.ack");
        // The other answer is written once `send` has staged its command (so after it removed any
        // old answer), and `send` waits for it to be there before its timeout can end.
        let late = {
            let (ack, cmd) = (ack.clone(), dir.join("51.cmd"));
            std::thread::spawn(move || {
                let began = Instant::now();
                while !cmd.exists() && began.elapsed() < Duration::from_secs(10) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                fs::write(&ack, "stop ok\n").expect("late ack");
            })
        };
        let why = control.send("start", Duration::from_millis(300)).expect_err("not its answer");
        late.join().expect("late");
        assert!(why.contains("didn't answer `start`"), "{why}");
        assert_eq!(fs::read_to_string(&ack).expect("the other answer stays"), "stop ok\n");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Another process (the MCP server, the desktop) holding the app's window is seen through the
    /// lock on `<pid>.window`: the window is refused while it is held, and opens once it is
    /// released. The lock is a file lock, held by an open file of its own here as it would be in
    /// another process.
    #[test]
    fn a_window_another_process_holds_is_refused() {
        let dir = temp("cross");
        let app = FakeApp::start(&dir, 52, true, false);
        let other = fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("52.window")).expect("window file");
        other.try_lock().expect("the other process's lock");
        let control = Control::new(&dir, 52);
        let why = measure(&control, Duration::ZERO, false, |_| panic!("no window")).expect_err("refused");
        assert_eq!(why, "a ui_updates window is already open on this app (pid 52) in another simee process: ask again when it ends");
        // Unlock explicitly, as `Window`'s drop does (#749): a child another test forks meanwhile
        // (`a_dropped_window_unlocks_while_a_child_holds_its_descriptor`) holds a copy of this
        // open file description until it execs, and a close alone would not release the lock.
        other.unlock().expect("the other process lets go");
        drop(other);
        measure(&control, Duration::ZERO, false, |_| {}).expect("once the other process let go");
        assert_eq!(app.finish(), ["start", "stop"]);
        // While this server's window is open, another process's lock on the file fails.
        let open = control.open().expect("open");
        let probe = fs::OpenOptions::new().write(true).open(dir.join("52.window")).expect("window file");
        assert!(probe.try_lock().is_err(), "this window holds the file lock");
        drop(open);
        probe.try_lock().expect("released when the window closes");
        let _ = fs::remove_dir_all(&dir);
    }

    /// A child that inherited the window's lock descriptor (another thread forked while the window
    /// was open, and the child hasn't exec'd yet) doesn't keep the dropped window's lock (#749).
    #[cfg(unix)]
    #[test]
    fn a_dropped_window_unlocks_while_a_child_holds_its_descriptor() {
        let dir = temp("inherited");
        fs::create_dir_all(&dir).expect("dir");
        let control = Control::new(&dir, 53);
        let open = control.open().expect("open");
        // The child's copy shares the window's open file description, as a fork's does.
        let shared = open._lock.try_clone().expect("dup");
        let mut child = std::process::Command::new("sleep").arg("30").stdin(shared).spawn().expect("child");
        drop(open);
        let reopened = control.open();
        let _ = child.kill();
        let _ = child.wait();
        reopened.expect("the dropped window's lock was released");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sweeps_what_dead_processes_left() {
        let dir = temp("sweep");
        fs::create_dir_all(&dir).expect("dir");
        for name in ["10.ready", "10.ack", "10.window", "10-0001.ag-trace", "11.ready", "12.ready", "notes.txt"] {
            fs::write(dir.join(name), b"x").expect("file");
        }
        Control::new(&dir, 12).sweep(|pid| pid == 11);
        assert_eq!(names(&dir), ["11.ready", "12.ready", "notes.txt"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn skips_or_causes_ask_for_trace_level_3_and_the_app_is_sent_it() {
        assert_eq!((level(&json!({})), level(&json!({"skips": false})), level(&json!({"skips": null}))), (Ok(1), Ok(1), Ok(1)));
        assert_eq!((level(&json!({"skips": true})), level(&json!({"causes": true}))), (Ok(3), Ok(3)));
        assert!(level(&json!({"skips": "yes"})).expect_err("a boolean").contains("skips must be true or false"));

        let dir = temp("level");
        let app = FakeApp::start(&dir, 60, true, false);
        measure_at(&Control::new(&dir, 60), 3, Duration::ZERO, false, |_| {}).expect("measured");
        measure(&Control::new(&dir, 60), Duration::ZERO, false, |_| {}).expect("measured");
        assert_eq!(app.finish(), ["start 3", "stop", "start", "stop"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_level_3_window_with_nothing_to_skip_answers_zero_and_says_how_it_counted() {
        let dir = temp("idle");
        let app = FakeApp::start(&dir, 62, true, false);
        let (summary, _) = measure_at(&Control::new(&dir, 62), 3, Duration::ZERO, false, |_| {}).expect("measured");
        app.finish();
        let r = trace_result("a", &summary, 5);
        assert_eq!(r["skips"], json!(0));
        assert!(r["nodes"].as_array().expect("nodes").iter().all(|n| n["skips"] == json!(0)));
        let limits = r["limits"].as_array().expect("limits");
        assert!(limits.iter().any(|l| l.as_str().is_some_and(|l| l.starts_with("skips: parent evaluations that wrote no new input"))));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_app_with_an_older_tracer_is_told_to_launch_again_for_levels() {
        let dir = temp("older");
        fs::create_dir_all(&dir).expect("dir");
        let control = Control::new(&dir, 61);
        let ack = dir.join("61.ack");
        let answer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            fs::write(&ack, "start 3 error: unknown command\n").expect("ack");
        });
        let why = control.start_at(3).expect_err("no levels");
        answer.join().expect("answered");
        assert!(why.contains("predates trace levels") && why.contains("ui_trace"), "{why}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_level_3_window_reports_skips_and_commits_key_the_frames() {
        let t = |name: &str| format!("StaticBody<ViewBodyAccessor<{name}>, MainThreadFlags>");
        let summary = Summary {
            first_s: Some(10.0),
            last_s: Some(10.5),
            updates: 3,
            skips: Some(4),
            views: vec![sim_trace::agtrace::View {
                name: t("X"),
                updates: 3,
                total_ms: 1.0,
                instances: 1,
                skips: Some(4),
                causes: vec!["@self (parent Root)".into()],
                by_cause: Some([("parent".to_owned(), 2), ("dynamic_property+parent".to_owned(), 1)].into_iter().collect()),
                module: None,
                app: None,
            }],
            timeline: vec![
                sim_trace::agtrace::Pass { t_s: 10.001, updates: 1, update_ms: 1.0 },
                // 12 ms after the first: the gap rule would make two frames; one commit makes one.
                sim_trace::agtrace::Pass { t_s: 10.013, updates: 1, update_ms: 1.0 },
                sim_trace::agtrace::Pass { t_s: 10.100, updates: 1, update_ms: 1.0 },
            ],
            ..Summary::default()
        };
        let plain = trace_result("a", &summary, 5);
        assert_eq!((plain["skips"].as_u64(), plain["nodes"][0]["skips"].as_u64(), plain["frames"].is_null()), (Some(4), Some(4), true));
        assert_eq!(plain["per_frame"].as_array().map(Vec::len), Some(3));
        // Without commits, limits say why frames is null and what would fill it (#736).
        assert!(plain["limits"].as_array().expect("limits").iter().any(|l| {
            l.as_str().is_some_and(|l| l.starts_with("frames: null: the trace has update passes") && l.contains("`Commit` signposts"))
        }));
        assert_eq!(plain["nodes"][0]["causes"], json!(["@self (parent Root)"]));
        // Each update's cause, counted (#735).
        assert_eq!(plain["nodes"][0]["cause"], json!({"parent": 2, "dynamic_property+parent": 1}));

        let commits = [10.02, 10.12, 10.3, 11.0];
        let r = trace_result_with("a", &summary, 5, Some(&commits));
        // Three commits inside the trace's span; the one at 11.0 is after it.
        assert_eq!(r["frames"].as_u64(), Some(3));
        let frames = r["per_frame"].as_array().expect("per_frame");
        assert_eq!(
            frames.iter().map(|f| (f["t_ms"].as_f64(), f["updates"].as_u64())).collect::<Vec<_>>(),
            [(Some(20.0), Some(2)), (Some(120.0), Some(1))]
        );
        assert!(
            r["limits"].as_array().expect("limits").iter().any(|l| l.as_str().is_some_and(|l| l.starts_with("frames: counts commits")))
        );
        // A pass after the last commit is its own frame.
        let after = trace_result_with("a", &summary, 5, Some(&[10.02]));
        assert_eq!(after["per_frame"].as_array().map(Vec::len), Some(2));
    }

    /// A fake in-device `log stream`: `lines` are written before it is handed over, and stopping
    /// it closes its output, as signaling the device's `log` does. `stopped` counts the stops.
    fn fake_stream(lines: &[String], stopped: &Arc<std::sync::atomic::AtomicUsize>) -> LogStream {
        use std::io::Write;
        let (reader, mut writer) = std::io::pipe().expect("pipe");
        for line in lines {
            writeln!(writer, "{line}").expect("write");
        }
        let stopped = stopped.clone();
        LogStream {
            reader: Box::new(reader),
            stop: Box::new(move || {
                stopped.fetch_add(1, Ordering::SeqCst);
                drop(writer);
            }),
        }
    }

    fn commit_line(pid: u32, ticks: u64) -> String {
        format!(
            r#"{{"subsystem":"com.apple.coreanimation","category":"Transaction","signpostName":"Commit","signpostType":"event","processID":{pid},"machTimestamp":{ticks}}}"#
        )
    }

    const QUICK: StreamTimes = StreamTimes { ready: Duration::from_secs(5), grace: Duration::ZERO, drain: Duration::from_secs(5) };
    const NS: signpost::StreamClock = signpost::StreamClock { timebase: signpost::Timebase { numer: 1, denom: 1 }, slept_ns: 0 };

    /// The stream is attached before the trace starts and stopped after it ends; its commits of
    /// the app inside the trace's span become `frames`, called commits in `limits`.
    #[test]
    fn a_windows_signpost_stream_fills_frames_with_commits() {
        let dir = temp("signposts");
        let app = FakeApp::start(&dir, 70, true, false);
        let span = agtrace::summarize(std::io::Cursor::new(TRACE), None).expect("summary");
        let (first, last) = (span.first_s.expect("first"), span.last_s.expect("last"));
        let ns = |s: f64| (s * 1e9) as u64;
        let mid = (first + last) / 2.0;
        let lines = [
            "Filtering the log data using \"subsystem == ...\"".to_owned(),
            commit_line(70, ns(first + 0.001)),
            commit_line(70, ns(mid)),
            commit_line(71, ns(mid)),
            commit_line(70, ns(last + 5.0)),
        ];
        let stopped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let order = Mutex::new(Vec::new());
        let (summary, raw, commits) = measure_with_commits(
            &Control::new(&dir, 70),
            1,
            Duration::ZERO,
            false,
            |_| order.lock().expect("order").push("window"),
            70,
            NS,
            QUICK,
            || {
                order.lock().expect("order").push("open");
                Ok(fake_stream(&lines, &stopped))
            },
        )
        .expect("measured");
        assert!(raw.is_none());
        assert_eq!(app.finish(), ["start", "stop"]);
        assert_eq!(*order.lock().expect("order"), ["open", "window"]);
        assert_eq!(stopped.load(Ordering::SeqCst), 1);
        let commits = commits.expect("commits");
        assert_eq!(commits.len(), 3, "the other process's commit is left out");
        let r = trace_result_signposts("a", &summary, 3, &Ok(commits));
        assert_eq!(r["frames"].as_u64(), Some(2), "the commit after the trace's span isn't counted");
        let limits: Vec<&str> = r["limits"].as_array().expect("limits").iter().filter_map(Value::as_str).collect();
        assert!(limits.iter().any(|l| l.starts_with("frames: counts commits")));
        assert!(limits.contains(&COMMITS_LIMIT));
        assert!(limits.iter().all(|l| !l.starts_with("frames: null")));
        let _ = fs::remove_dir_all(&dir);
    }

    /// A stream that can't start, ends at once or says nothing leaves the window as it was:
    /// measured, `frames` null, and `limits` says why; a stream that was started is stopped.
    #[test]
    fn a_stream_that_fails_leaves_the_window_without_frames() {
        let dir = temp("signposts-fail");
        let app = FakeApp::start(&dir, 72, true, false);
        let control = Control::new(&dir, 72);
        let (summary, _, commits) =
            measure_with_commits(&control, 1, Duration::ZERO, false, |_| {}, 72, NS, QUICK, || Err("no `log` in the runtime".into()))
                .expect("measured anyway");
        let why = commits.expect_err("no stream");
        assert_eq!(why, "no `log` in the runtime");
        let r = trace_result_signposts("a", &summary, 3, &Err(why));
        assert!(r["frames"].is_null());
        let limits: Vec<&str> = r["limits"].as_array().expect("limits").iter().filter_map(Value::as_str).collect();
        assert!(
            limits.iter().any(|l| l.starts_with("frames: null: the device's `log stream --signpost` didn't run")
                && l.ends_with("no `log` in the runtime"))
        );
        assert!(!limits.contains(&COMMITS_LIMIT));

        // Ends before its first line: an empty stream whose writer is already gone. Its `log` is
        // gone too, so it isn't signaled: the pid may be another process's.
        let (reader, writer) = std::io::pipe().expect("pipe");
        drop(writer);
        let signaled = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = signaled.clone();
        let stop = Box::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        let ended = Attached::attach(LogStream { reader: Box::new(reader), stop }, Duration::from_secs(5));
        assert!(ended.err().is_some_and(|e| e.contains("ended before")));
        assert_eq!(signaled.load(Ordering::SeqCst), 0);

        // Silent: stopped after `ready`.
        let stopped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let silent = Attached::attach(fake_stream(&[], &stopped), Duration::from_millis(30));
        assert!(silent.err().is_some_and(|e| e.contains("printed nothing")));
        assert_eq!(stopped.load(Ordering::SeqCst), 1);

        // A window that fails stops the stream it started.
        let stopped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let banner = ["Filtering the log data".to_owned()];
        let no_swiftui = FakeApp::start(&dir, 73, false, false);
        let refused = measure_with_commits(
            &Control::new(&dir, 73),
            1,
            Duration::ZERO,
            false,
            |_| {},
            73,
            NS,
            QUICK,
            || Ok(fake_stream(&banner, &stopped)),
        );
        assert!(refused.is_err());
        assert_eq!(stopped.load(Ordering::SeqCst), 1);
        no_swiftui.finish();
        assert_eq!(app.finish(), ["start", "stop"]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A stream whose output ends during the window (the device's `log` exited) is never signaled
    /// afterwards, at `finish` or on drop: its pid may be another process's by then. What it said
    /// before it ended is kept.
    #[test]
    fn a_stream_that_ended_is_never_stopped() {
        use std::io::Write;
        let (reader, mut writer) = std::io::pipe().expect("pipe");
        writeln!(writer, "Filtering the log data").expect("write");
        writeln!(writer, "{}", commit_line(74, 1_000)).expect("write");
        let signaled = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = signaled.clone();
        let stop = Box::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        let mut attached = Attached::attach(LogStream { reader: Box::new(reader), stop }, Duration::from_secs(5)).expect("attached");
        drop(writer);
        // The reader has seen the end before the stop would be sent: waited for, not left to the
        // grace, which a loaded host's scheduler can outrun.
        let until = Instant::now() + Duration::from_secs(20);
        while !attached.ended {
            assert!(Instant::now() < until, "the reader reported the end");
            attached.note_end();
            std::thread::sleep(Duration::from_millis(1));
        }
        let text = attached.finish(Duration::from_millis(200), Duration::from_secs(5));
        assert_eq!(signaled.load(Ordering::SeqCst), 0);
        assert_eq!(signpost::commits(&text.text, Some(74), NS).len(), 1);
    }

    /// A window refused because another is open on the app never starts the stream (nor waits
    /// for it to be ready).
    #[test]
    fn a_window_refused_for_another_never_starts_the_stream() {
        let dir = temp("signposts-busy");
        fs::create_dir_all(&dir).expect("dir");
        let control = Control::new(&dir, 75);
        let held = control.open().expect("first window");
        let opened = std::sync::atomic::AtomicBool::new(false);
        let refused = measure_with_commits(
            &control,
            1,
            Duration::ZERO,
            false,
            |_| {},
            75,
            NS,
            QUICK,
            || {
                opened.store(true, Ordering::SeqCst);
                Err("not asked".into())
            },
        );
        assert!(refused.err().is_some_and(|e| e.contains("already open")));
        assert!(!opened.load(Ordering::SeqCst));
        drop(held);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The window's stream clock carries the host's sleep: commits stamped on the continuous
    /// clock, 20 hours ahead of the trace's, still land in the window and count as frames.
    #[test]
    fn commits_after_a_host_sleep_land_in_the_window() {
        let dir = temp("signposts-slept");
        let app = FakeApp::start(&dir, 76, true, false);
        let span = agtrace::summarize(std::io::Cursor::new(TRACE), None).expect("summary");
        let (first, last) = (span.first_s.expect("first"), span.last_s.expect("last"));
        let slept_ns: u64 = 71_642_615_561_542;
        // Apple silicon's timebase: 24 MHz ticks of the continuous clock.
        let timebase = signpost::Timebase { numer: 125, denom: 3 };
        let ticks = |uptime_s: f64| ((uptime_s * 1e9 + slept_ns as f64) * 3.0 / 125.0).round() as u64;
        let lines =
            ["Filtering the log data".to_owned(), commit_line(76, ticks(first + 0.001)), commit_line(76, ticks((first + last) / 2.0))];
        let stopped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let clock = signpost::StreamClock { timebase, slept_ns };
        let (summary, _, commits) = measure_with_commits(
            &Control::new(&dir, 76),
            1,
            Duration::ZERO,
            false,
            |_| {},
            76,
            clock,
            QUICK,
            || Ok(fake_stream(&lines, &stopped)),
        )
        .expect("measured");
        let commits = commits.expect("commits");
        let r = trace_result_signposts("a", &summary, 3, &Ok(commits.clone()));
        assert_eq!(r["frames"].as_u64(), Some(2), "{commits:?} vs [{first}, {last}]");
        // Read as uptime ticks (the clock before #736's fix), they are all past the trace.
        let unshifted = signpost::StreamClock { timebase, slept_ns: 0 };
        let text = lines.join("\n");
        let r = trace_result_signposts("a", &summary, 3, &Ok(signpost::commits(&text, Some(76), unshifted)));
        assert_eq!(r["frames"].as_u64(), Some(0));
        app.finish();
        let _ = fs::remove_dir_all(&dir);
    }

    /// A stream with no commit of the app gives `frames` 0, and `limits` says it may be the stream.
    #[test]
    fn a_stream_without_commits_says_so() {
        let summary = agtrace::summarize(std::io::Cursor::new(TRACE), None).expect("summary");
        let r = trace_result_signposts("a", &summary, 3, &Ok(Vec::new()));
        assert_eq!(r["frames"].as_u64(), Some(0));
        assert!(
            r["limits"]
                .as_array()
                .expect("limits")
                .iter()
                .any(|l| l.as_str().is_some_and(|l| l.starts_with("frames: 0: the device's `log stream` delivered no")))
        );
    }

    /// The sample app's module list, as the tracer wrote it on an iOS 27.2 simulator.
    const MODULES: &str = include_str!("../../sim-trace/testdata/agtrace-updates-sample-ios27.2.modules");

    /// A library that lists the app's modules at `stop`: the rows say whose each view is, the list
    /// is removed with the trace, and the limits say how names were classed.
    #[test]
    fn the_apps_module_list_classes_the_rows_and_is_removed() {
        let dir = temp("modules");
        let app = FakeApp::start_with(&dir, 63, true, false, Some(MODULES));
        let (summary, _) = measure(&Control::new(&dir, 63), Duration::ZERO, false, |_| {}).expect("measured");
        assert_eq!(app.finish(), ["start", "stop"]);
        assert_eq!(names(&dir), ["63.ready", "63.window"]);
        assert!(summary.modules);
        let r = trace_result("dev.simee.research.updates", &summary, 100);
        let nodes = r["nodes"].as_array().expect("nodes");
        let root = nodes.iter().find(|n| n["name"] == "RootView").expect("RootView");
        assert_eq!((root["module"].as_str(), root["app"].as_bool()), (Some("UpdatesSample"), Some(true)));
        assert!(nodes.iter().any(|n| n["app"] == json!(false) && n["module"].is_null()), "framework views");
        let limits = r["limits"].as_array().expect("limits");
        assert!(limits.iter().any(|l| l.as_str().is_some_and(|l| l.starts_with("modules: the app's own views"))));
        assert!(!limits.iter().any(|l| l.as_str().is_some_and(|l| l.starts_with("names carry no module"))));

        // A library that writes no list (built before #737), or one this side can't read: one row
        // a name, as before.
        for list in [None, Some("2\napp\tX\tRootView\n")] {
            let app = FakeApp::start_with(&dir, 64, true, false, list);
            let (summary, _) = measure(&Control::new(&dir, 64), Duration::ZERO, false, |_| {}).expect("measured");
            app.finish();
            assert!(!summary.modules);
            let r = trace_result("a", &summary, 100);
            assert!(r["nodes"].as_array().expect("nodes").iter().all(|n| n["module"].is_null() && n["app"].is_null()));
            assert!(
                r["limits"].as_array().expect("limits").iter().any(|l| l.as_str().is_some_and(|l| l.starts_with("names carry no module")))
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// The UIKit limit (#741): every window says UIKit isn't counted and how much of it SwiftUI's
    /// graph took, from the sample app's trace (all SwiftUI: 31.8 ms of 3,017 ms), from a window in
    /// which no body ran, and from a trace that spans no time.
    #[test]
    fn every_window_says_uikit_isnt_counted_and_swiftuis_share() {
        let uikit = |r: &Value| {
            r["limits"]
                .as_array()
                .expect("limits")
                .iter()
                .filter_map(Value::as_str)
                .find(|l| l.starts_with("UIKit: "))
                .map(str::to_owned)
                .expect("a UIKit limit")
        };
        let summary = agtrace::summarize(std::io::Cursor::new(TRACE), None).expect("summary");
        let line = uikit(&trace_result("dev.simee.research.updates", &summary, 3));
        assert!(line.contains("UIKit views, their layout and drawing are not counted"), "{line}");
        assert!(line.contains("took 31.8 ms of the 3017 ms window (1.1 %)"), "{line}");
        assert!(line.contains("the rest is UIKit, Core Animation, the app's own code and idle time"), "{line}");
        assert!(!line.contains("no SwiftUI view body ran"), "{line}");

        // A UIKit screen: passes (a hosted SwiftUI control's layout, say) but no body in the window.
        let idle = Summary { first_s: Some(1.0), last_s: Some(3.0), graph_ms: 4.0, ..Summary::default() };
        let line = uikit(&trace_result("a", &idle, 3));
        assert!(line.starts_with("UIKit: no SwiftUI view body ran in the window, and UIKit views"), "{line}");
        assert!(line.contains("took 4.0 ms of the 2000 ms window (0.2 %)"), "{line}");

        let line = uikit(&trace_result("a", &Summary::default(), 3));
        assert!(line.ends_with("the trace spans no time, so SwiftUI's share of the window is unknown"), "{line}");
        // Instruments' limits are its own: the caller's.
        assert!(result("instruments", "a", &summary, 2000.0, 3, &[])["limits"].as_array().is_some_and(Vec::is_empty));
    }

    #[test]
    fn reads_the_window_and_top_parameters() {
        assert_eq!(window(&json!({})), Ok(Duration::from_secs(5)));
        assert_eq!(window(&json!({"duration_s": 0.5})), Ok(Duration::from_millis(500)));
        assert_eq!(window(&json!({"duration_s": 300})), Ok(Duration::from_secs(300)));
        for bad in [json!(0), json!(-1), json!(301), json!("5")] {
            assert!(window(&json!({"duration_s": bad})).is_err(), "{bad}");
        }
        assert_eq!((top(&json!({})), top(&json!({"top": 3}))), (Ok(50), Ok(3)));
        assert!(top(&json!({"top": 0})).is_err() && top(&json!({"top": "x"})).is_err());
        assert_eq!(dir("/data/tmp/"), PathBuf::from("/data/tmp/simee-uitrace"));
    }

    #[test]
    fn the_result_has_the_shared_shape() {
        let summary = agtrace::summarize(std::io::Cursor::new(TRACE), None).expect("summary");
        let r = trace_result("dev.simee.research.updates", &summary, 3);
        assert_eq!(
            (r["platform"].as_str(), r["framework"].as_str(), r["source"].as_str(), r["app"].as_str()),
            (Some("ios"), Some("swiftui"), Some("trace"), Some("dev.simee.research.updates"))
        );
        // The trace's own span: 3.02 s between start and stop.
        assert_eq!(r["duration_ms"], 3017);
        assert_eq!(
            (r["exact"].as_bool(), r["frames"].is_null(), r["skips"].is_null(), r["record"].is_null()),
            (Some(true), true, true, true)
        );
        assert_eq!(r["updates"].as_u64(), Some(summary.updates));
        assert_eq!(r["passes"].as_u64(), Some(u64::from(summary.passes)));
        let nodes = r["nodes"].as_array().expect("nodes");
        assert_eq!(nodes.len(), 3);
        assert_eq!((nodes[0]["name"].as_str(), nodes[0]["updates"].as_u64()), (Some("PulseDot"), Some(182)));
        assert!(nodes[0]["file"].is_null() && nodes[0]["line"].is_null() && nodes[0]["skips"].is_null());
        assert_eq!(nodes[0]["causes"], json!([]));
        assert!(nodes[0]["total_ms"].as_f64().expect("ms") > 0.0);
        assert_eq!(r["truncated"].as_u64(), Some(summary.views.len() as u64 - 3));
        // One entry a frame: the cells' passes in a frame are folded into it.
        let frames = r["per_frame"].as_array().expect("per_frame");
        assert!(frames.len() >= 175 && frames.len() < summary.timeline.len(), "{} of {}", frames.len(), summary.timeline.len());
        assert_eq!(frames.iter().map(|f| f["updates"].as_u64().expect("updates")).sum::<u64>(), summary.updates);
        assert!(frames.windows(2).all(|w| w[0]["t_ms"].as_f64() < w[1]["t_ms"].as_f64()));
        assert!(frames[0]["t_ms"].as_f64().expect("t") >= 0.0 && frames.last().expect("last")["t_ms"].as_f64().expect("t") <= 3017.0);
        assert!(r["limits"].as_array().expect("limits").iter().any(|l| l.as_str().is_some_and(|l| l.starts_with("skips:"))));
        // A trace that ended inside a record is not exact.
        let cut = Summary { truncated: true, ..summary.clone() };
        assert_eq!(trace_result("a", &cut, 3)["exact"], json!(false));
        // Nothing measured is still a result.
        let empty = trace_result("a", &Summary::default(), 50);
        assert_eq!(
            (empty["updates"].as_u64(), empty["duration_ms"].as_u64(), empty["nodes"].as_array().map(Vec::len)),
            (Some(0), Some(0), Some(0))
        );
    }
}
