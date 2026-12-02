//! `logs` on Android: the guest's console and logcat, for any running device by name, in the shape
//! iOS's `logs` has (a list of lines).
//!
//! With `stream` the first call starts one `adb logcat` for the device in this (long-running)
//! process and later calls answer from what it has read, so a window that polls reads its own
//! device's log over its own connection, and two devices stream independently. A device's stream
//! lives in a ring of at most [`RING_BYTES`], and stops by itself once nobody has read it for
//! [`IDLE`], or by [`SILENT`] when it has printed nothing at all: a log nobody shows costs nothing.
//! Without `stream`, or when adb can't reach the
//! device (not running, no adb, a device it refuses), the answer is what emu wrote to the AVD's
//! state directory: the console's critical lines and the logcat file, the last boot's too.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::sleep;
use std::time::{Duration, Instant};

use serde_json::Value;
use sim_android::Android;

use crate::params::{opt_bool, opt_u64, str_param};

/// The bytes of log lines one device's stream keeps; the oldest go first.
const RING_BYTES: usize = 4 << 20;

/// How long a stream nobody reads keeps running.
const IDLE: Duration = Duration::from_secs(30);

/// How long a stream whose output closed on its own soon after starting (adb can't read the
/// device) is left alone before the next call starts another.
const RETRY: Duration = Duration::from_secs(5);

/// How long a stream may print nothing before it is stopped (adb is waiting for a device it
/// doesn't know), and how long after that no new one is started.
const SILENT: Duration = Duration::from_secs(10);
const SILENT_RETRY: Duration = Duration::from_secs(30);

/// How long the first call waits for a new stream's first line before answering with none.
const FIRST_LINE: Duration = Duration::from_millis(1_500);

/// Lines `logs` answers when `lines` isn't given.
const DEFAULT_LINES: u64 = 1_000;

/// `logs`' window (default `1m`), line cap and whether it answers from the device's stream.
pub(crate) fn options(p: &Value) -> Result<(Duration, usize, bool), String> {
    let last = str_param(p, "last").unwrap_or("1m");
    let window = window(last).ok_or_else(|| format!("last must be a count and a unit, <n>s, <n>m, <n>h or <n>d (not `{last}`)"))?;
    if p.get("predicate").is_some_and(|v| !v.is_null()) {
        return Err("`predicate` is an iOS log predicate; an Android device's log has no predicate to filter by".into());
    }
    let lines = match opt_u64(p, "lines") {
        Some(0) => return Err("lines must be at least 1".into()),
        n => n.unwrap_or(DEFAULT_LINES),
    };
    let lines = usize::try_from(lines).unwrap_or(usize::MAX);
    Ok((window, lines, opt_bool(p, "stream")?.unwrap_or(false)))
}

/// A `last` window: `<n>s`, `<n>m`, `<n>h` or `<n>d`, with `n` above 0.
fn window(last: &str) -> Option<Duration> {
    let unit = match last.chars().last()? {
        's' => 1,
        'm' => 60,
        'h' => 3_600,
        'd' => 86_400,
        _ => return None,
    };
    let n: u64 = last[..last.len() - 1].parse().ok().filter(|&n| n > 0)?;
    Some(Duration::from_secs(n.checked_mul(unit)?))
}

/// `logs` for the device `d`: the console's critical lines (at most a quarter of `lines`), then
/// the newest logcat lines of the window, `lines` in all, oldest first.
pub(crate) fn logs(android: &Android, d: &sim_android::Device, p: &Value) -> Result<Value, String> {
    let (last, lines, stream) = options(p)?;
    let dir = d.avd.as_ref().map(|a| a.dir.clone());
    let mut out = dir.as_ref().map_or_else(Vec::new, |dir| sim_android::console_log_tail(dir, lines / 4));
    let rest = lines - out.len();
    let live = match (stream, &d.running) {
        (true, Some(running)) => d.adb(android).ok().and_then(|adb| {
            let (serial, source) = (running.serial(), AdbSource(adb));
            let (tail, fresh, clock) =
                with_streams(|streams| streams.acquire(&serial, running.pid, &source).map(|(t, f)| (t, f, streams.clock.clone()))).ok()?;
            answer(&tail, fresh, &serial, last, rest, &clock).ok()
        }),
        _ => None,
    };
    match live {
        Some(live) => out.extend(live),
        None => out.extend(dir.map_or_else(Vec::new, |dir| sim_android::logcat_tail(&dir, rest))),
    }
    Ok(out.into_iter().map(Value::String).collect())
}

/// Each running device's stream (by adb serial), owned by this process.
static STREAMS: Mutex<Option<Streams>> = Mutex::new(None);

fn with_streams<T>(f: impl FnOnce(&mut Streams) -> T) -> T {
    let mut guard = STREAMS.lock().unwrap_or_else(PoisonError::into_inner);
    f(guard.get_or_insert_with(|| Streams::new(RING_BYTES, IDLE, Arc::new(Instant::now))))
}

/// Ends every stream of this process, so a test leaves no `adb logcat` behind.
#[cfg(all(test, unix))]
pub(crate) fn end_all() {
    with_streams(|streams| streams.kept.values().for_each(|k| lock(&k.tail).end()));
}

/// Where a device's lines come from: a running `adb logcat`.
trait Source {
    fn open(&self) -> Result<Pipe, String>;
}

/// A running stream: its output, and how to stop it.
struct Pipe {
    reader: Box<dyn Read + Send>,
    stop: Box<dyn FnOnce() + Send>,
}

/// `adb logcat` on one device.
struct AdbSource(sim_android::apps::Adb);

impl Source for AdbSource {
    fn open(&self) -> Result<Pipe, String> {
        let stream = self.0.logcat_stream()?;
        let handle = stream.handle;
        Ok(Pipe { reader: Box::new(stream.reader), stop: Box::new(move || handle.stop()) })
    }
}

/// The lines a stream has read, each with when it arrived, up to a byte budget.
struct Ring {
    lines: VecDeque<(Instant, String)>,
    bytes: usize,
    capacity: usize,
}

impl Ring {
    fn new(capacity: usize) -> Ring {
        Ring { lines: VecDeque::new(), bytes: 0, capacity }
    }

    fn push(&mut self, now: Instant, line: String) {
        self.bytes += line.len() + 1;
        self.lines.push_back((now, line));
        while self.bytes > self.capacity
            && let Some((_, old)) = self.lines.pop_front()
        {
            self.bytes -= old.len() + 1;
        }
    }

    /// The newest `n` lines that arrived within `window` of `now`, oldest first.
    fn window(&self, now: Instant, window: Duration, n: usize) -> Vec<String> {
        let since = now.checked_sub(window);
        let mut out: Vec<String> =
            self.lines.iter().rev().take_while(|(at, _)| since.is_none_or(|s| *at >= s)).take(n).map(|(_, l)| l.clone()).collect();
        out.reverse();
        out
    }
}

/// The time the streams' deadlines read; a test moves it, so a timing test asserts on order.
type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// One device's stream: its ring, and what stops it.
struct Tail {
    ring: Ring,
    ended: bool,
    /// No new stream is started before this, and why: its output closed soon after it started
    /// (adb gave up on the device), or it was stopped for printing nothing.
    refuse: Option<(Instant, &'static str)>,
    /// When a call last read it.
    used: Instant,
    started: Instant,
    stop: Option<Box<dyn FnOnce() + Send>>,
}

impl Tail {
    fn end(&mut self) {
        self.ended = true;
        if let Some(stop) = self.stop.take() {
            stop();
        }
    }
}

type SharedTail = Arc<Mutex<Tail>>;

/// Starts a named thread running a job.
type Spawner<'a> = dyn Fn(&str, Box<dyn FnOnce() + Send>) -> std::io::Result<()> + 'a;

fn lock(tail: &SharedTail) -> MutexGuard<'_, Tail> {
    tail.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Kept {
    /// The emulator process the stream belongs to: a device that boots again is another stream.
    boot: i32,
    tail: SharedTail,
}

struct Streams {
    kept: HashMap<String, Kept>,
    capacity: usize,
    idle: Duration,
    silent: Duration,
    clock: Clock,
}

impl Streams {
    fn new(capacity: usize, idle: Duration, clock: Clock) -> Streams {
        Streams { kept: HashMap::new(), capacity, idle, silent: SILENT, clock }
    }

    /// The newest `n` lines of the window `last` from `serial`'s stream, starting it (and ending one
    /// of an earlier boot) as needed. `Err`: the stream can't be had (it won't start, or it ended
    /// just after it did). [`logs`] takes the stream under the registry's lock ([`Streams::acquire`])
    /// and reads it after, so a new stream's wait for its first line doesn't hold up other devices.
    #[cfg(all(test, unix))]
    fn lines(&mut self, serial: &str, boot: i32, last: Duration, n: usize, source: &impl Source) -> Result<Vec<String>, String> {
        let (tail, fresh) = self.acquire(serial, boot, source)?;
        answer(&tail, fresh, serial, last, n, &self.clock)
    }

    /// `serial`'s running stream for this boot, and whether it was started by this call.
    fn acquire(&mut self, serial: &str, boot: i32, source: &impl Source) -> Result<(SharedTail, bool), String> {
        if let Some(kept) = self.kept.get(serial) {
            let mut t = lock(&kept.tail);
            if kept.boot == boot {
                if !t.ended {
                    // Under the lock: the idle stop can't end it between this check and the read.
                    t.used = (self.clock)();
                    return Ok((kept.tail.clone(), false));
                }
                if let Some((until, why)) = t.refuse
                    && (self.clock)() < until
                {
                    return Err(format!("`adb logcat` on {serial} {why}"));
                }
            }
            t.end();
        }
        self.kept.remove(serial);
        let tail = self.start(source)?;
        self.kept.insert(serial.to_owned(), Kept { boot, tail: tail.clone() });
        Ok((tail, true))
    }

    fn start(&self, source: &impl Source) -> Result<SharedTail, String> {
        self.start_with(source, &|name, job| std::thread::Builder::new().name(name.into()).spawn(job).map(drop))
    }

    /// [`Streams::start`] with the threads started by `spawn`. When one can't start, the stream
    /// is ended (its `adb logcat` killed and reaped) before the error is returned.
    fn start_with(&self, source: &impl Source, spawn: &Spawner) -> Result<SharedTail, String> {
        let Pipe { reader, stop } = source.open()?;
        let now = (self.clock)();
        let tail = Arc::new(Mutex::new(Tail {
            ring: Ring::new(self.capacity),
            ended: false,
            refuse: None,
            used: now,
            started: now,
            stop: Some(stop),
        }));
        let (reading, clock) = (tail.clone(), self.clock.clone());
        let timed = clock.clone();
        let (watched, idle, silent) = (tail.clone(), self.idle, self.silent);
        let started = spawn("simee-logcat", Box::new(move || read_log(reader, &reading, &*clock))).and_then(|()| {
            spawn(
                "simee-logcat-idle",
                Box::new(move || {
                    let every = (idle.min(silent) / 4).min(Duration::from_secs(5));
                    loop {
                        sleep(every);
                        let mut t = lock(&watched);
                        if t.ended {
                            return;
                        }
                        if timed().saturating_duration_since(t.used) >= idle {
                            t.end();
                            return;
                        }
                        // Reading it doesn't keep a stream that has printed nothing: it is not
                        // showing anything, and a poll would keep it forever.
                        if t.ring.lines.is_empty() && timed().saturating_duration_since(t.started) >= silent {
                            t.refuse = Some((timed() + SILENT_RETRY, "printed nothing for a while"));
                            t.end();
                            return;
                        }
                    }
                }),
            )
        });
        if let Err(e) = started {
            lock(&tail).end();
            return Err(e.to_string());
        }
        Ok(tail)
    }
}

/// The newest `n` lines of the window `last` in `tail`. A new stream's first call waits for its
/// first line (adb answers within a moment). `Err`: it ended with nothing read, or hasn't printed
/// anything yet, on this call and on every later one until it does (or is stopped for it).
fn answer(tail: &SharedTail, fresh: bool, serial: &str, last: Duration, n: usize, clock: &Clock) -> Result<Vec<String>, String> {
    if fresh {
        let deadline = Instant::now() + FIRST_LINE;
        loop {
            let t = lock(tail);
            if t.ended || !t.ring.lines.is_empty() || Instant::now() >= deadline {
                break;
            }
            drop(t);
            sleep(Duration::from_millis(10));
        }
    }
    let now = clock();
    let mut t = lock(tail);
    if t.ended && t.ring.lines.is_empty() {
        return Err(format!("`adb logcat` on {serial} ended"));
    }
    // Still running but silent (adb is starting its server, or waiting for the device): every
    // call is answered from the AVD's files, as a poll that got none would blank its view. The
    // stream stays for a while: adb may only be slow.
    if t.ring.lines.is_empty() {
        t.used = now;
        return Err(format!("`adb logcat` on {serial} has printed nothing yet"));
    }
    t.used = now;
    Ok(t.ring.window(now, last, n))
}

/// Reads a stream's lines into its ring until its output closes, then ends it (which stops and
/// reaps the process if it is still there).
fn read_log(reader: Box<dyn Read + Send>, tail: &SharedTail, clock: &(dyn Fn() -> Instant + Send + Sync)) {
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        // Bytes, not `lines()`: a guest's log may hold invalid UTF-8, which must not end it.
        if !reader.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
            break;
        }
        let line = String::from_utf8_lossy(&buf).trim_end_matches(['\n', '\r']).to_owned();
        let mut t = lock(tail);
        if t.ended {
            return;
        }
        t.ring.push(clock(), line);
    }
    let mut t = lock(tail);
    if !t.ended {
        t.refuse = Some((t.started + RETRY, "ended just after it started"));
    }
    t.end();
}

#[cfg(test)]
mod tests;
