//! iOS `logs {stream: true}`'s kept streams (#117, #139): one in-device `log stream --style compact`
//! per device and boot, read into a ring that later calls answer their window from. The ring, the
//! windows and which predicate a stream carries are `sim_core::log_stream`; this is the threads
//! and locks around them, and `ios.rs` spawns the stream. Builds and tests on every host.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::sleep;
use std::time::{Duration, Instant};

use sim_core::log_stream::{self, Cursor, Readers, Ring};
use sim_core::reuse::BootKey;

use crate::params::err;

/// Where a device's log comes from: a running stream, or one window read from the log store.
pub(crate) trait LogSource {
    /// Starts `log stream --style compact`, filtered by `predicate`.
    fn stream(&self, predicate: Option<&str>) -> Result<LogPipe, String>;
    /// `log show --style compact --last <last>`, filtered by `predicate`.
    fn show(&self, last: &str, predicate: Option<&str>) -> Result<Vec<String>, String>;
}

/// How a running stream is stopped: a signal, never a spawn or a wait (#139).
pub(crate) type Stop = Box<dyn FnOnce() + Send>;

/// A running stream: its output, and how to stop it.
pub(crate) struct LogPipe {
    pub(crate) reader: Box<dyn std::io::Read + Send>,
    pub(crate) stop: Stop,
}

/// The host's time as Unix milliseconds.
pub(crate) type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// The host's wall clock, which the compact lines' timestamps are read against.
pub(crate) fn wall_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A stream's state, shared with the thread reading it and the one stopping it when idle.
struct Tail {
    /// Which stream this is, for a `logs_watch` cursor.
    id: u64,
    ring: Ring,
    /// Its output closed (the device shut down, or it was stopped).
    ended: bool,
    used: i64,
    stop: Option<Stop>,
    /// It exited by itself before its column header: `log stream` refused its predicate.
    refused: bool,
}

/// One read of a stream for `logs_watch`.
struct Step {
    cursor: Cursor,
    lines: Vec<String>,
    more: bool,
    missed: bool,
}

impl Tail {
    /// The lines after `from` (none for no cursor: where the stream stands), and where that
    /// leaves the cursor. A cursor of another stream, or ahead of this one, starts again.
    fn step(&self, from: Option<Cursor>, max: usize) -> Step {
        let at = |next| Cursor { stream: self.id, next };
        let read = from.filter(|c| c.stream == self.id).and_then(|c| self.ring.read(c.next, max));
        match (from, read) {
            (Some(_), Some(r)) => Step { cursor: at(r.next), lines: r.lines, more: r.more, missed: r.missed },
            (from, _) => Step { cursor: at(self.ring.arrived()), lines: Vec::new(), more: false, missed: from.is_some() },
        }
    }

    /// Marks it ended and lets go of its lines; returns how to stop the stream, for the caller
    /// to call once it holds no lock.
    #[must_use]
    fn end(&mut self) -> Option<Stop> {
        let stop = if self.ended { None } else { self.stop.take() };
        self.ended = true;
        self.ring.clear();
        stop
    }
}

type SharedTail = Arc<Mutex<Tail>>;

/// Ends a stream, signaling it after its lock is released.
fn end(tail: &SharedTail) {
    let stop = held(tail).end();
    if let Some(stop) = stop {
        stop();
    }
}

/// A device's stream: the boot it is for and the predicate it carries.
struct Kept {
    key: BootKey,
    filter: Option<String>,
    tail: SharedTail,
}

/// How long a predicate that ended a stream before its header goes to `log show` alone rather
/// than spawning `log stream` again on every read (#1720).
pub(crate) const REFUSED_FOR: Duration = Duration::from_secs(600);

/// A device's stream and who reads it.
#[derive(Default)]
struct Slot {
    kept: Option<Kept>,
    readers: Readers,
    /// Predicates `log stream` refused lately, with when (at most `log_stream::READERS`).
    refused: Vec<(String, i64)>,
    /// The boot `refused` is for: a new boot forgets them (#1750).
    refused_in: Option<BootKey>,
}

impl Slot {
    /// Whether `predicate` was refused within `REFUSED_FOR` of `now`; forgets older refusals.
    fn refuses(&mut self, predicate: &str, now: i64) -> bool {
        let window = i64::try_from(REFUSED_FOR.as_millis()).unwrap_or(i64::MAX);
        self.refused.retain(|(_, at)| now.saturating_sub(*at) < window);
        self.refused.iter().any(|(p, _)| p == predicate)
    }

    /// Forgets the refusals of an earlier boot: a stream that ended before its header because
    /// the device shut down refused nothing, and a new boot tries every predicate again.
    fn boot(&mut self, key: BootKey) {
        if self.refused_in != Some(key) {
            self.refused.clear();
            self.refused_in = Some(key);
        }
    }

    fn refuse(&mut self, predicate: &str, now: i64) {
        self.refused.retain(|(p, _)| p != predicate);
        if self.refused.len() == log_stream::READERS {
            self.refused.remove(0);
        }
        self.refused.push((predicate.to_owned(), now));
    }
}

/// One log stream per device, kept for the boot it started in, stopped when it is idle for `idle`.
///
/// The map of devices is locked only to find a device's slot: starting a stream (a CoreSimulator
/// call) waits for nothing but other calls on that device, and stopping one (a signal) happens
/// after every lock is released, so one device's stream never holds up another's (#139).
pub(crate) struct LogStreams {
    devices: Mutex<HashMap<String, Arc<Mutex<Slot>>>>,
    /// `stop_all` ran: no stream starts again in this process.
    closed: AtomicBool,
    /// The last stream id handed out: increasing, so a cursor of an earlier stream never matches.
    last_id: AtomicU64,
    capacity: usize,
    idle: Duration,
    clock: Clock,
}

impl LogStreams {
    pub(crate) fn new(capacity: usize, idle: Duration, clock: Clock) -> Self {
        Self { devices: Mutex::default(), closed: AtomicBool::new(false), last_id: AtomicU64::new(0), capacity, idle, clock }
    }

    fn slot(&self, udid: &str) -> Arc<Mutex<Slot>> {
        held(&self.devices).entry(udid.to_owned()).or_default().clone()
    }

    /// The lines of the window `last` from `udid`'s stream, starting it (and stopping one from an
    /// earlier boot or for another predicate) as needed; `None` when `log show` answers instead.
    pub(crate) fn window(
        &self,
        udid: &str,
        key: Option<BootKey>,
        last: &str,
        predicate: Option<&str>,
        source: &impl LogSource,
    ) -> Option<Vec<String>> {
        let slot = self.slot(udid);
        let mut stale = None;
        let lines = self.window_in(&mut held(&slot), key, last, predicate, source, &mut stale);
        if let Some(tail) = stale {
            end(&tail);
        }
        lines
    }

    fn window_in(
        &self,
        slot: &mut Slot,
        key: Option<BootKey>,
        last: &str,
        predicate: Option<&str>,
        source: &impl LogSource,
        stale: &mut Option<SharedTail>,
    ) -> Option<Vec<String>> {
        let (tail, now) = self.kept(slot, key, predicate, source, stale)?;
        let mut tail = held(&tail);
        // It may have ended (idle, or the device shut down) since the check above released the
        // lock: its ring is empty then, so `log show` answers rather than a bare header.
        if tail.ended {
            return None;
        }
        tail.used = now;
        tail.ring.window(now, log_stream::window(last)?)
    }

    /// The running stream for this boot that carries `predicate`, started (and one from an
    /// earlier boot or for another predicate stopped, into `stale`) as needed, and the time of
    /// the call; `None` when `log show` answers instead.
    fn kept(
        &self,
        slot: &mut Slot,
        key: Option<BootKey>,
        predicate: Option<&str>,
        source: &impl LogSource,
        stale: &mut Option<SharedTail>,
    ) -> Option<(SharedTail, i64)> {
        let Some(key) = key else {
            *stale = slot.kept.take().map(|k| k.tail);
            return None;
        };
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        let now = (self.clock)();
        slot.boot(key);
        // When every recent reader asks for one predicate, the device filters: `log stream
        // --predicate` takes the same NSPredicate `log show` does. Otherwise the stream reads
        // everything and a read with a predicate goes to `log show` (the compact lines don't
        // carry every field a predicate can name).
        slot.readers.ask(predicate, now, self.idle);
        // A stream whose predicate `log stream` refused ended before its header: remember it, so
        // the reads asking for it go to `log show` alone for a while rather than each spawning a
        // stream that ends at once (#1720). Only a stream of this boot counts: one from an earlier
        // boot most likely ended because the device shut down (#1750).
        let refused = slot.kept.as_ref().filter(|k| held(&k.tail).refused).map(|k| (k.key, k.filter.clone()));
        if let Some((boot, filter)) = refused {
            if let Some(p) = filter.filter(|_| boot == key) {
                slot.refuse(&p, now);
            }
            *stale = slot.kept.take().map(|k| k.tail);
        }
        let filter = slot.readers.filter().map(str::to_owned);
        if filter.as_deref().is_some_and(|p| slot.refuses(p, now)) {
            // The stream would carry it, and would end at once: no stream; `log show` answers.
            if let Some(k) = slot.kept.take() {
                *stale = Some(k.tail);
            }
            return None;
        }
        let running = slot.kept.as_ref().is_some_and(|k| k.key == key && k.filter == filter && !held(&k.tail).ended);
        if !running {
            if let Some(k) = slot.kept.take() {
                *stale = Some(k.tail);
            }
            let tail = self.start(source, filter.as_deref()).ok()?;
            slot.kept = Some(Kept { key, filter, tail });
        }
        let kept = slot.kept.as_ref()?;
        if kept.filter.as_deref() != predicate {
            return None;
        }
        Some((kept.tail.clone(), now))
    }

    /// `logs_watch`: the lines of `udid`'s stream after `cursor`, waiting up to `wait` for one,
    /// starting the stream when there is none. Holds no lock while it waits (#4020).
    ///
    /// Without a cursor nothing is answered but where the stream stands. A cursor of another
    /// stream (the one it followed ended, or idled out, or simee restarted) is answered the same
    /// way with `missed`, since what the old stream logged since is gone.
    pub(crate) fn watch(
        &self,
        udid: &str,
        key: Option<BootKey>,
        cursor: Option<Cursor>,
        wait: Duration,
        max: usize,
        source: &impl LogSource,
    ) -> Result<Watched, String> {
        let slot = self.slot(udid);
        let deadline = Instant::now() + wait;
        let mut cursor = cursor;
        loop {
            let mut stale = None;
            let found = self.kept(&mut held(&slot), key, None, source, &mut stale);
            if let Some(tail) = stale {
                end(&tail);
            }
            let (tail, now) = found.ok_or_else(|| "the device's log stream isn't available (is it booted?): read `logs`".to_owned())?;
            let step = {
                let mut tail = held(&tail);
                if tail.ended {
                    None
                } else {
                    tail.used = now;
                    Some(tail.step(cursor, max))
                }
            };
            // It ended between `kept` and the read: ask again, which starts another.
            let Some(step) = step else {
                if Instant::now() >= deadline {
                    return Err("the device's log stream ended".into());
                }
                sleep(Duration::from_millis(10));
                continue;
            };
            let started = cursor.is_none();
            let at = Instant::now();
            if started || step.missed || !step.lines.is_empty() || at >= deadline {
                return Ok(Watched { cursor: step.cursor, lines: step.lines, more: step.more, missed: step.missed });
            }
            cursor = Some(step.cursor);
            sleep(WATCH_POLL.min(deadline - at));
        }
    }

    /// Stops every stream, and starts none after (`simee serve`'s shutdown): the in-device
    /// `log stream`s end now rather than at their next write to a closed pipe.
    pub(crate) fn stop_all(&self) {
        self.closed.store(true, Ordering::Release);
        let slots: Vec<_> = held(&self.devices).values().cloned().collect();
        for slot in slots {
            let kept = held(&slot).kept.take();
            if let Some(kept) = kept {
                end(&kept.tail);
            }
        }
    }

    /// Stops `udid`'s kept stream now, if it has one running; whether there was one.
    pub(crate) fn stop(&self, udid: &str) -> bool {
        let kept = held(&self.slot(udid)).kept.take();
        kept.is_some_and(|k| {
            let running = !held(&k.tail).ended;
            end(&k.tail);
            running
        })
    }

    /// A stream id: the start time in milliseconds, or one past the last id when that isn't later.
    fn next_id(&self, now: i64) -> u64 {
        let now = u64::try_from(now).unwrap_or(0);
        self.last_id.try_update(Ordering::AcqRel, Ordering::Acquire, |last| Some(now.max(last + 1))).map_or(now, |last| now.max(last + 1))
    }

    fn start(&self, source: &impl LogSource, predicate: Option<&str>) -> Result<SharedTail, String> {
        let LogPipe { reader, stop } = source.stream(predicate)?;
        let now = (self.clock)();
        let tail = Arc::new(Mutex::new(Tail {
            id: self.next_id(now),
            ring: Ring::new(self.capacity, now),
            ended: false,
            used: now,
            stop: Some(stop),
            refused: false,
        }));
        let (reading, clock) = (tail.clone(), self.clock.clone());
        std::thread::Builder::new().name("simee-logs".into()).spawn(move || read_log(reader, &reading, &*clock)).map_err(err)?;
        let (watched, clock, idle) = (tail.clone(), self.clock.clone(), self.idle);
        let idle_ms = i64::try_from(idle.as_millis()).unwrap_or(i64::MAX);
        std::thread::Builder::new()
            .name("simee-logs-idle".into())
            .spawn(move || {
                let every = (idle / 4).min(Duration::from_secs(15));
                loop {
                    sleep(every);
                    let stop = {
                        let mut tail = held(&watched);
                        if tail.ended {
                            return;
                        }
                        if clock().saturating_sub(tail.used) < idle_ms {
                            continue;
                        }
                        tail.end()
                    };
                    if let Some(stop) = stop {
                        stop();
                    }
                    return;
                }
            })
            .map_err(err)?;
        Ok(tail)
    }
}

/// The longest one `logs_watch` call waits.
pub(crate) const WATCH_MAX_WAIT: Duration = Duration::from_secs(60);

/// How often a waiting `logs_watch` looks at the ring again: it is memory, so this is cheap.
const WATCH_POLL: Duration = Duration::from_millis(100);

/// The most lines one `logs_watch` answer holds; a full answer says `more`.
pub(crate) const WATCH_LINES: usize = 2_000;

/// What `logs_watch` answers: the lines after the caller's cursor, the cursor to pass next, whether
/// more are waiting, and whether lines were lost before they were read.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Watched {
    pub cursor: Cursor,
    pub lines: Vec<String>,
    pub more: bool,
    pub missed: bool,
}

/// What an iOS `logs_watch` call asks: `cursor` and `wait_ms` (at most [`WATCH_MAX_WAIT`]).
#[derive(Debug)]
pub(crate) struct WatchOptions {
    pub cursor: Option<Cursor>,
    pub wait: Duration,
}

impl WatchOptions {
    pub(crate) fn parse(p: &serde_json::Value) -> Result<Self, String> {
        // Android's filters: the stream carries every process's lines, so say so rather than
        // answer as if one had been applied.
        for name in ["bundle_id", "tag", "min_level"] {
            if p.get(name).is_some_and(|v| !v.is_null()) {
                return Err(format!(
                    "`{name}` filters Android's logcat; an iOS device's `logs_watch` follows every process's lines and has no such filter"
                ));
            }
        }
        let cursor = match p.get("cursor") {
            None | Some(serde_json::Value::Null) => None,
            Some(v) => Some(Cursor::parse(v.as_str().ok_or_else(|| format!("`cursor` must be a string, not {v}"))?)?),
        };
        let wait = match p.get("wait_ms") {
            None | Some(serde_json::Value::Null) => Duration::ZERO,
            Some(v) => {
                Duration::from_millis(v.as_u64().ok_or_else(|| format!("`wait_ms` must be a whole number of milliseconds, not {v}"))?)
            }
        };
        Ok(Self { cursor, wait: wait.min(WATCH_MAX_WAIT) })
    }
}

/// `logs_watch`'s answer: `{cursor, lines, more?, missed?}`.
pub(crate) fn watch_answer(got: Watched) -> serde_json::Value {
    let mut out = serde_json::json!({"cursor": got.cursor.encode(), "lines": got.lines});
    if got.more {
        out["more"] = true.into();
    }
    if got.missed {
        out["missed"] = true.into();
    }
    out
}

/// Whether a `logs` call stops the device's kept stream: only `stop_stream: true` does. `stream:
/// false` and no `stream` are plain reads that leave a stream other readers use alone (a client
/// that fills in schema defaults sends `stream: false` on every read).
pub(crate) fn stops_stream(stop_stream: Option<bool>) -> bool {
    stop_stream == Some(true)
}

/// `logs`' answer: the lines, as an array; after a call that stopped a stream, an object that
/// says so (`stream_stopped`) beside the lines.
pub(crate) fn answer(lines: Vec<String>, stopped: bool) -> serde_json::Value {
    let lines: Vec<_> = lines.into_iter().map(serde_json::Value::String).collect();
    if stopped { serde_json::json!({"stream_stopped": true, "lines": lines}) } else { lines.into() }
}

/// What an iOS `logs` call asks beyond the kept stream and `last` (#2477): where its read starts
/// (`since`, Unix ms) and whether it goes through one of the two paths (it names `since` or
/// `backend`). Android's `buffer` and `clear` are refused: the unified log has no buffers to pick
/// or empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Routed {
    pub since_ms: Option<i64>,
    pub routed: bool,
}

pub(crate) fn routed(p: &serde_json::Value, stream: bool) -> Result<Routed, String> {
    if p.get("buffer").is_some_and(|v| !v.is_null()) {
        return Err("`buffer` names an Android log buffer; an iOS device's unified log has none (use predicate)".into());
    }
    if p.get("clear").and_then(serde_json::Value::as_bool) == Some(true) {
        return Err("`clear` empties an Android device's log buffers; an iOS device's unified log can't be cleared".into());
    }
    let since_ms = sim_core::log_query::parse_since(p)?;
    let routed = since_ms.is_some() || p.get("backend").is_some_and(|v| !v.is_null());
    if routed && stream {
        return Err("stream answers from the device's kept stream; backend and since read the device's log once (`log show`)".into());
    }
    Ok(Routed { since_ms, routed })
}

/// `log show`'s arguments: compact lines from `since` (`--start`, to the second, UTC) or for the
/// window `last` (`--last`), filtered by `predicate`.
pub(crate) fn show_args(last: &str, since_ms: Option<i64>, predicate: Option<&str>) -> Vec<String> {
    let mut args = vec!["show".to_owned(), "--style".into(), "compact".into()];
    match since_ms {
        Some(ms) => args.extend(["--start".to_owned(), sim_core::log_query::log_show_start(ms)]),
        None => args.extend(["--last".to_owned(), last.to_owned()]),
    }
    if let Some(pred) = predicate {
        args.extend(["--predicate".to_owned(), pred.to_owned()]);
    }
    args
}

/// A routed read's result on both paths: the lines `re` keeps.
pub(crate) fn result(lines: Vec<String>, re: Option<&sim_core::log_query::LinePattern>) -> serde_json::Value {
    serde_json::json!({"lines": sim_core::log_query::matching(sim_core::log_query::without_log_header(lines), re)})
}

/// Reads a stream's lines into its ring until its output closes.
fn read_log(reader: Box<dyn std::io::Read + Send>, tail: &SharedTail, clock: &dyn Fn() -> i64) {
    use std::io::BufRead;
    let mut reader = std::io::BufReader::new(reader);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&buf);
        let line = text.trim_end_matches(['\n', '\r']);
        let now = clock();
        let mut tail = held(tail);
        if tail.ended {
            return;
        }
        tail.ring.push(now, line);
    }
    // It exited by itself: nothing to stop.
    let mut tail = held(tail);
    if !tail.ended && !tail.ring.header() {
        tail.refused = true;
    }
    tail.stop = None;
    let _ = tail.end();
}

#[cfg(test)]
mod routed_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn since_and_backend_route_a_read_and_androids_options_are_refused() {
        assert_eq!(routed(&json!({}), false), Ok(Routed { since_ms: None, routed: false }));
        assert_eq!(routed(&json!({"since": 5}), false), Ok(Routed { since_ms: Some(5), routed: true }));
        assert_eq!(routed(&json!({"backend": "stock"}), false), Ok(Routed { since_ms: None, routed: true }));
        assert_eq!(routed(&json!({"clear": false, "buffer": null}), true), Ok(Routed { since_ms: None, routed: false }));
        assert!(routed(&json!({"buffer": "crash"}), false).expect_err("buffer").contains("Android"));
        assert!(routed(&json!({"clear": true}), false).expect_err("clear").contains("can't be cleared"));
        assert!(routed(&json!({"since": 5}), true).expect_err("stream").contains("kept stream"));
        assert!(routed(&json!({"since": "x"}), false).is_err());
    }

    #[test]
    fn show_reads_from_since_or_for_the_window() {
        assert_eq!(show_args("1m", None, None), ["show", "--style", "compact", "--last", "1m"]);
        assert_eq!(
            show_args("1m", Some(1_765_270_800_500), Some("process == \"x\"")),
            ["show", "--style", "compact", "--start", "2025-12-09 09:00:00+0000", "--predicate", "process == \"x\""]
        );
        let re = sim_core::log_query::parse_regex(&json!({"regex": "b"})).expect("ok");
        assert_eq!(result(vec!["a".into(), "b".into()], re.as_ref()), json!({"lines": ["b"]}));
    }

    #[test]
    fn a_routed_read_drops_logs_column_header() {
        let lines = vec!["Timestamp               Ty Process[PID:TID]".to_owned(), "2025-12-09 a".into()];
        assert_eq!(result(lines, None), json!({"lines": ["2025-12-09 a"]}));
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::io::Write;
    use std::sync::mpsc;

    use super::*;

    const HEADER: &str = "Timestamp               Ty Process[PID:TID]";
    /// 2026-11-26 21:35:04.000 as Unix milliseconds: the test clock's start, the device's local
    /// time being UTC.
    const T: i64 = 1_795_728_904_000;

    /// A compact line logged at `ms` (on 2026-11-26).
    fn line(ms: i64, text: &str) -> String {
        let of_day = (ms - (T - 77_704_000)).rem_euclid(86_400_000);
        let (h, m, s, milli) = (of_day / 3_600_000, of_day / 60_000 % 60, of_day / 1_000 % 60, of_day % 1_000);
        format!("2026-11-26 {h:02}:{m:02}:{s:02}.{milli:03} Df a[1:2] {text}")
    }

    /// One stream the fake started: where its lines are written, its predicate, and whether it
    /// was stopped.
    struct Started {
        writer: Arc<Mutex<Option<std::io::PipeWriter>>>,
        stopped: Arc<AtomicBool>,
        predicate: Option<String>,
    }

    impl Started {
        fn write(&self, line: &str) {
            let mut w = held(&self.writer);
            writeln!(w.as_mut().expect("stream open"), "{line}").expect("write");
        }
        fn close(&self) {
            held(&self.writer).take();
        }
        fn stopped(&self) -> bool {
            self.stopped.load(Ordering::Acquire)
        }
    }

    /// A stop that says it began on `began`, then waits for `release`.
    struct SlowStop {
        began: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
    }

    /// A device log: streams the test writes, and a `log show` that says it was asked.
    #[derive(Default)]
    struct FakeLog {
        started: RefCell<Vec<Started>>,
        shown: Cell<u32>,
        /// The next stream's stop is slow.
        slow: RefCell<Option<SlowStop>>,
    }

    impl LogSource for FakeLog {
        fn stream(&self, predicate: Option<&str>) -> Result<LogPipe, String> {
            let (reader, writer) = std::io::pipe().map_err(err)?;
            let writer = Arc::new(Mutex::new(Some(writer)));
            let stopped = Arc::new(AtomicBool::new(false));
            let (w, s, slow) = (writer.clone(), stopped.clone(), self.slow.borrow_mut().take());
            let stop = move || {
                if let Some(slow) = slow {
                    let _ = slow.began.send(());
                    let _ = slow.release.recv();
                }
                s.store(true, Ordering::Release);
                held(&w).take();
            };
            self.started.borrow_mut().push(Started { writer, stopped, predicate: predicate.map(str::to_owned) });
            Ok(LogPipe { reader: Box::new(reader), stop: Box::new(stop) })
        }

        fn show(&self, last: &str, _: Option<&str>) -> Result<Vec<String>, String> {
            self.shown.set(self.shown.get() + 1);
            Ok(vec![format!("shown {last}")])
        }
    }

    /// A clock the test moves.
    fn clock() -> (Arc<Mutex<i64>>, Clock) {
        let at = Arc::new(Mutex::new(T));
        let read = at.clone();
        (at, Arc::new(move || *held(&read)))
    }

    fn advance(at: &Mutex<i64>, by: Duration) {
        *held(at) += i64::try_from(by.as_millis()).expect("ms");
    }

    fn now(at: &Mutex<i64>) -> i64 {
        *held(at)
    }

    fn key(n: u64) -> Option<BootKey> {
        BootKey::of(true, Some(n), None)
    }

    /// What `logs` answers: the stream's window, else `log show`.
    fn logs(streams: &LogStreams, source: &FakeLog, key: Option<BootKey>, last: &str, predicate: Option<&str>) -> Vec<String> {
        streams.window("UDID", key, last, predicate, source).unwrap_or_else(|| source.show(last, predicate).expect("shown"))
    }

    /// Waits (up to 2 s) until `done`, looking every millisecond: a subscription's test waits
    /// on a line 240 times, and a 10 ms poll made that 11 to 14 s of sleeping (#795).
    fn until(mut done: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if done() {
                return;
            }
            sleep(Duration::from_millis(1));
        }
        assert!(done(), "timed out");
    }

    fn kept(streams: &LogStreams, udid: &str) -> Option<SharedTail> {
        let slot = held(&streams.devices).get(udid).cloned()?;
        held(&slot).kept.as_ref().map(|k| k.tail.clone())
    }

    fn kept_lines(streams: &LogStreams) -> usize {
        kept(streams, "UDID").map_or(0, |t| held(&t).ring.len())
    }

    fn last_kept(streams: &LogStreams) -> Option<String> {
        kept(streams, "UDID").and_then(|t| held(&t).ring.last().map(str::to_owned))
    }

    fn streams(capacity: usize, idle: Duration) -> (Arc<Mutex<i64>>, LogStreams) {
        let (at, clock) = clock();
        (at, LogStreams::new(capacity, idle, clock))
    }

    #[test]
    fn later_calls_answer_from_the_stream_the_first_started() {
        let (at, streams) = streams(1 << 20, Duration::from_secs(300));
        let source = FakeLog::default();
        assert_eq!(logs(&streams, &source, key(1), "10s", None), ["shown 10s"], "nothing streamed before the first call");
        assert_eq!(source.started.borrow().len(), 1);
        assert_eq!(source.started.borrow()[0].predicate, None);
        advance(&at, Duration::from_secs(20));
        let (one, two) = (line(now(&at), "one"), line(now(&at) + 1, "two"));
        for l in [HEADER, &one, "  continued", &two] {
            source.started.borrow()[0].write(l);
        }
        until(|| kept_lines(&streams) == 3);
        advance(&at, Duration::from_secs(1));
        let lines = logs(&streams, &source, key(1), "10s", None);
        assert_eq!(lines, [HEADER, &one, "  continued", &two]);
        advance(&at, Duration::from_secs(2));
        assert_eq!(logs(&streams, &source, key(1), "1s", None), [HEADER], "an empty window keeps the header, as log show does");
        assert_eq!((source.shown.get(), source.started.borrow().len()), (1, 1), "answered without spawning");
    }

    #[test]
    fn windows_before_the_stream_and_other_predicates_go_to_log_show() {
        let (at, streams) = streams(1 << 20, Duration::from_secs(300));
        let source = FakeLog::default();
        logs(&streams, &source, key(1), "1m", None);
        source.started.borrow()[0].write(HEADER);
        advance(&at, Duration::from_secs(30));
        assert_eq!(logs(&streams, &source, key(1), "1m", None), ["shown 1m"], "the stream has run for 30 s of the minute");
        assert_eq!(logs(&streams, &source, key(1), "boot", None), ["shown boot"]);
        assert_eq!(
            logs(&streams, &source, key(1), "10s", Some("process == \"a\"")),
            ["shown 10s"],
            "a reader without a predicate is recent: the stream stays unfiltered"
        );
        assert_eq!(source.started.borrow().len(), 1);
        assert_eq!(logs(&streams, &source, None, "10s", None), ["shown 10s"], "boots can't be told apart");
        assert!(source.started.borrow()[0].stopped(), "and the stream from before is stopped");
        assert_eq!(source.shown.get(), 5);
    }

    #[test]
    fn a_predicate_every_reader_asks_for_goes_to_the_device() {
        let (at, streams) = streams(1 << 20, Duration::from_secs(300));
        let source = FakeLog::default();
        let pred = Some("process == \"a\"");
        assert_eq!(logs(&streams, &source, key(1), "10s", pred), ["shown 10s"]);
        assert_eq!(source.started.borrow()[0].predicate.as_deref(), pred, "the device filters");
        let filtering = "Filtering the log data using \"process == \\\"a\\\"\"";
        advance(&at, Duration::from_secs(20));
        let one = line(now(&at), "one");
        for l in [filtering, HEADER, &one] {
            source.started.borrow()[0].write(l);
        }
        until(|| kept_lines(&streams) == 1);
        advance(&at, Duration::from_secs(1));
        assert_eq!(logs(&streams, &source, key(1), "10s", pred), [filtering, HEADER, &one], "answered from the filtered stream");
        assert_eq!(logs(&streams, &source, key(1), "10s", Some("process == \"b\"")), ["shown 10s"], "another predicate");
        assert_eq!(source.started.borrow().len(), 2, "the stream restarts unfiltered");
        assert!(source.started.borrow()[0].stopped());
        assert_eq!(source.started.borrow()[1].predicate, None);
        assert_eq!(logs(&streams, &source, key(1), "10s", pred), ["shown 10s"], "the first predicate goes to log show now");
        assert_eq!(source.started.borrow().len(), 2, "and doesn't restart the stream while both are recent");
        // Once the other reader has been gone for the idle time, the stream carries the
        // predicate again.
        advance(&at, Duration::from_secs(299));
        logs(&streams, &source, key(1), "10s", pred);
        assert_eq!(source.started.borrow().len(), 2);
        advance(&at, Duration::from_secs(1));
        logs(&streams, &source, key(1), "10s", pred);
        assert_eq!(source.started.borrow().len(), 3);
        assert_eq!(source.started.borrow()[2].predicate.as_deref(), pred);
    }

    #[test]
    fn a_predicate_log_stream_refuses_goes_to_log_show_alone_for_a_while() {
        let (at, streams) = streams(1 << 20, Duration::from_secs(300));
        let source = FakeLog::default();
        let pred = Some("bogus ==");
        assert_eq!(logs(&streams, &source, key(1), "10s", pred), ["shown 10s"]);
        assert_eq!(source.started.borrow()[0].predicate.as_deref(), pred);
        // `log stream` refuses the predicate: it prints an error and exits before its header.
        source.started.borrow()[0].write("log: Error: invalid predicate");
        source.started.borrow()[0].close();
        until(|| kept(&streams, "UDID").is_some_and(|t| held(&t).ended));
        for _ in 0..5 {
            advance(&at, Duration::from_secs(1));
            assert_eq!(logs(&streams, &source, key(1), "10s", pred), ["shown 10s"]);
        }
        assert_eq!(source.started.borrow().len(), 1, "no stream spawned again for the refused predicate");
        assert!(kept(&streams, "UDID").is_none(), "and none is kept");
        // Once the refusal is old, the predicate is tried again.
        // It was refused at the first read after the stream ended, 1 s in.
        advance(&at, REFUSED_FOR - Duration::from_secs(5));
        assert_eq!(logs(&streams, &source, key(1), "10s", pred), ["shown 10s"]);
        assert_eq!(source.started.borrow().len(), 1, "still refused");
        advance(&at, Duration::from_secs(1));
        logs(&streams, &source, key(1), "10s", pred);
        assert_eq!(source.started.borrow().len(), 2);
        assert_eq!(source.started.borrow()[1].predicate.as_deref(), pred);
        // A reader with no predicate still streams.
        logs(&streams, &source, key(1), "10s", None);
        assert_eq!(source.started.borrow().len(), 3);
        assert_eq!(source.started.borrow()[2].predicate, None);
        // A stream with a predicate that ends after its header isn't refused.
        advance(&at, Duration::from_secs(300));
        let other = Some("process == \"a\"");
        logs(&streams, &source, key(1), "10s", other);
        assert_eq!(source.started.borrow()[3].predicate.as_deref(), other);
        source.started.borrow()[3].write(HEADER);
        source.started.borrow()[3].close();
        until(|| kept(&streams, "UDID").is_some_and(|t| held(&t).ended));
        logs(&streams, &source, key(1), "10s", other);
        assert_eq!(source.started.borrow().len(), 5, "it starts again on the next read");
        assert_eq!(source.started.borrow()[4].predicate.as_deref(), other);
    }

    #[test]
    fn a_stream_that_ends_before_its_header_in_a_shutdown_refuses_nothing_in_the_next_boot() {
        let (at, streams) = streams(1 << 20, Duration::from_secs(300));
        let source = FakeLog::default();
        let pred = Some("process == \"a\"");
        let refused = |streams: &LogStreams| {
            let slot = held(&streams.devices).get("UDID").cloned().expect("slot");
            held(&slot).refused.len()
        };
        // A read with a valid predicate arrives as the device shuts down: its stream ends before
        // its header, as a refused one would.
        logs(&streams, &source, key(1), "10s", pred);
        source.started.borrow()[0].close();
        until(|| kept(&streams, "UDID").is_some_and(|t| held(&t).ended));
        // The next read is in the next boot: the earlier boot's stream refused nothing.
        advance(&at, Duration::from_secs(30));
        assert_eq!(logs(&streams, &source, key(2), "10s", pred), ["shown 10s"]);
        assert_eq!(refused(&streams), 0, "not recorded");
        assert_eq!(source.started.borrow().len(), 2, "the predicate streams");
        assert_eq!(source.started.borrow()[1].predicate.as_deref(), pred);
        advance(&at, Duration::from_secs(11));
        let one = line(now(&at), "one");
        source.started.borrow()[1].write(HEADER);
        source.started.borrow()[1].write(&one);
        until(|| kept_lines(&streams) == 1);
        advance(&at, Duration::from_secs(1));
        assert_eq!(logs(&streams, &source, key(2), "10s", pred), [HEADER, &one], "answered from the stream");
        // A read in the dying boot itself records the refusal, for that boot only: the next
        // boot forgets it.
        advance(&at, Duration::from_secs(1));
        logs(&streams, &source, key(3), "10s", pred);
        assert_eq!(source.started.borrow().len(), 3);
        source.started.borrow()[2].close();
        until(|| kept(&streams, "UDID").is_some_and(|t| held(&t).ended));
        advance(&at, Duration::from_secs(1));
        assert_eq!(logs(&streams, &source, key(3), "10s", pred), ["shown 10s"]);
        assert_eq!((refused(&streams), source.started.borrow().len()), (1, 3), "refused in boot 3: no stream");
        advance(&at, Duration::from_secs(30));
        logs(&streams, &source, key(4), "10s", pred);
        assert_eq!(refused(&streams), 0, "a new boot forgets it");
        assert_eq!(source.started.borrow().len(), 4, "and the predicate streams well within REFUSED_FOR");
        assert_eq!(source.started.borrow()[3].predicate.as_deref(), pred);
    }

    /// A subscription's reads: `seconds` of one read a second of `last`, with a line arriving
    /// each second; how many of them `log show` answered. The stream's ring holds `keep` lines.
    fn shown_by_a_subscription(last: &str, keep: usize, seconds: i64) -> (u32, usize) {
        // The heavy-log case: a boot fills the ring in a few seconds.
        let capacity = keep * log_stream::entry_cost(&line(T, "0000"));
        let (at, streams) = streams(capacity, Duration::from_secs(300));
        let source = FakeLog::default();
        logs(&streams, &source, key(1), last, None);
        source.started.borrow()[0].write(HEADER);
        for second in 1..=seconds {
            advance(&at, Duration::from_secs(1));
            let l = line(now(&at), &format!("{second:04}"));
            source.started.borrow()[0].write(&l);
            until(|| last_kept(&streams).as_deref() == Some(l.as_str()));
            logs(&streams, &source, key(1), last, None);
        }
        (source.shown.get(), source.started.borrow().len())
    }

    #[test]
    fn a_short_window_read_every_second_stops_spawning_log_show_once_the_stream_is_that_old() {
        // The logs resource asks for a 5 s window (`sim-mcp`'s LOG_WINDOW) once a second. A ring
        // that holds a boot's 10 s of lines answers every read after the first 5 s from the
        // stream: `log show` ran for the first read, then for the 5 reads that reach back
        // before the stream started, and never after.
        let (shown, streams) = shown_by_a_subscription("5s", 10, 120);
        assert_eq!(streams, 1, "one stream the whole time");
        assert_eq!(shown, 1 + 4, "the first read and the four before the stream is 5 s old, then none for 115 more");
        // A window the ring can't hold falls back on every read: the cost of a 30 s window on
        // a just-booted device.
        let (shown, _) = shown_by_a_subscription("30s", 10, 120);
        assert_eq!(shown, 1 + 120);
    }

    #[test]
    fn a_new_boot_or_a_closed_stream_starts_another() {
        let (at, streams) = streams(1 << 20, Duration::from_secs(300));
        let source = FakeLog::default();
        logs(&streams, &source, key(1), "10s", None);
        logs(&streams, &source, key(2), "10s", None);
        assert!(source.started.borrow()[0].stopped(), "the earlier boot's stream is stopped");
        assert_eq!(source.started.borrow().len(), 2);
        source.started.borrow()[1].close();
        until(|| kept(&streams, "UDID").is_some_and(|t| held(&t).ended));
        advance(&at, Duration::from_secs(1));
        logs(&streams, &source, key(2), "10s", None);
        assert_eq!(source.started.borrow().len(), 3);
        assert!(!source.started.borrow()[1].stopped(), "a stream that exited isn't signaled");
    }

    #[test]
    fn an_idle_stream_stops() {
        let (at, streams) = streams(1 << 20, Duration::from_millis(40));
        let source = FakeLog::default();
        logs(&streams, &source, key(1), "10s", None);
        sleep(Duration::from_millis(100));
        assert!(!source.started.borrow()[0].stopped(), "no time passed on its clock");
        advance(&at, Duration::from_millis(40));
        until(|| source.started.borrow()[0].stopped());
        logs(&streams, &source, key(1), "10s", None);
        assert_eq!(source.started.borrow().len(), 2, "the next call starts another");
    }

    #[test]
    fn stopping_one_devices_stream_holds_up_no_other_call() {
        let (_, streams) = streams(1 << 20, Duration::from_secs(300));
        let streams = Arc::new(streams);
        let (began_tx, began) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let stopping = {
            let streams = streams.clone();
            std::thread::spawn(move || {
                let source = FakeLog::default();
                *source.slow.borrow_mut() = Some(SlowStop { began: began_tx, release: release_rx });
                streams.window("A", key(1), "10s", None, &source);
                // A reboot: the first boot's stream stops, slowly.
                streams.window("A", key(2), "10s", None, &source);
                source.started.borrow().iter().map(Started::stopped).collect::<Vec<_>>()
            })
        };
        began.recv_timeout(Duration::from_secs(2)).expect("the stop began");
        // While it is being stopped, calls on another device and on the same one go on.
        let (done_tx, done) = mpsc::channel();
        let other = {
            let streams = streams.clone();
            std::thread::spawn(move || {
                let source = FakeLog::default();
                streams.window("B", key(1), "10s", None, &source);
                done_tx.send("B").expect("send");
                streams.window("A", key(2), "10s", None, &source);
                done_tx.send("A").expect("send");
                source.started.borrow().len()
            })
        };
        let answered: Vec<_> = (0..2).map(|_| done.recv_timeout(Duration::from_secs(2))).collect();
        release.send(()).expect("release");
        assert_eq!(answered, [Ok("B"), Ok("A")], "neither waited for the stop");
        assert_eq!(other.join().expect("other"), 1, "B started its stream; A's second boot already had one");
        assert_eq!(stopping.join().expect("stopping"), [true, false]);
    }

    #[test]
    fn stop_all_stops_every_stream_and_starts_none_after() {
        let (_, streams) = streams(1 << 20, Duration::from_secs(300));
        let source = FakeLog::default();
        streams.window("A", key(1), "10s", None, &source);
        streams.window("B", key(1), "10s", Some("process == \"b\""), &source);
        assert_eq!(source.started.borrow().len(), 2);
        streams.stop_all();
        assert!(source.started.borrow().iter().all(Started::stopped), "every stream stopped");
        assert!(kept(&streams, "A").is_none() && kept(&streams, "B").is_none());
        assert_eq!(streams.window("A", key(1), "10s", None, &source), None, "log show answers");
        assert_eq!(source.started.borrow().len(), 2, "and no stream starts again");
    }

    #[test]
    fn stop_ends_the_devices_stream_and_says_whether_there_was_one() {
        let (_, streams) = streams(1 << 20, Duration::from_secs(300));
        let source = FakeLog::default();
        assert!(!streams.stop("A"), "nothing kept yet");
        streams.window("A", key(1), "10s", None, &source);
        streams.window("B", key(1), "10s", None, &source);
        assert!(streams.stop("A"));
        let started = source.started.borrow();
        assert!(started[0].stopped() && !started[1].stopped(), "only A's stream stopped");
        assert!(!streams.stop("A"), "already stopped");
        drop(started);
        streams.window("A", key(1), "10s", None, &source);
        assert_eq!(source.started.borrow().len(), 3, "a later stream read starts anew");
    }

    #[test]
    fn only_stop_stream_true_stops_the_stream() {
        assert!(stops_stream(Some(true)));
        assert!(!stops_stream(Some(false)) && !stops_stream(None), "`stream: false` is a plain read");
    }

    #[test]
    fn answer_says_when_a_stream_was_stopped() {
        let lines = vec!["a".to_owned()];
        assert_eq!(answer(lines.clone(), false), serde_json::json!(["a"]));
        assert_eq!(answer(lines, true), serde_json::json!({"stream_stopped": true, "lines": ["a"]}));
    }

    fn watch(streams: &LogStreams, source: &FakeLog, cursor: Option<Cursor>, wait: Duration, max: usize) -> Watched {
        streams.watch("UDID", key(1), cursor, wait, max, source).expect("watched")
    }

    #[test]
    fn a_watch_without_a_cursor_says_where_the_stream_stands_and_then_follows_it() {
        let (_, streams) = streams(1 << 20, Duration::from_secs(300));
        let source = FakeLog::default();
        let first = watch(&streams, &source, None, Duration::from_secs(5), 10);
        assert_eq!((first.lines.len(), first.cursor.next, first.missed), (0, 0, false), "no past lines, and it doesn't wait");
        assert_eq!(source.started.borrow().len(), 1);
        let one = line(T + 10, "one");
        for l in [HEADER, &one, &line(T + 11, "two")] {
            source.started.borrow()[0].write(l);
        }
        until(|| kept_lines(&streams) == 2);
        let got = watch(&streams, &source, Some(first.cursor), Duration::ZERO, 1);
        assert_eq!((got.lines, got.more, got.missed), (vec![one], true, false), "one line, and more waits");
        let got = watch(&streams, &source, Some(got.cursor), Duration::ZERO, 10);
        assert_eq!((got.lines, got.more), (vec![line(T + 11, "two")], false));
        let got = watch(&streams, &source, Some(got.cursor), Duration::ZERO, 10);
        assert!(got.lines.is_empty() && !got.missed);
        assert_eq!(source.started.borrow().len(), 1, "one stream served every call");
        assert_eq!(source.shown.get(), 0, "and log show was never asked");
    }

    #[test]
    fn a_watch_waits_for_a_line_without_holding_the_device() {
        let (_, streams) = streams(1 << 20, Duration::from_secs(300));
        let source = FakeLog::default();
        let start = watch(&streams, &source, None, Duration::ZERO, 10);
        source.started.borrow()[0].write(HEADER);
        let writer = source.started.borrow()[0].writer.clone();
        let t = std::thread::spawn(move || {
            sleep(Duration::from_millis(150));
            writeln!(held(&writer).as_mut().expect("open"), "{}", line(T + 5, "late")).expect("write");
        });
        let began = Instant::now();
        let got = watch(&streams, &source, Some(start.cursor), Duration::from_secs(5), 10);
        t.join().expect("writer");
        assert_eq!(got.lines, [line(T + 5, "late")]);
        assert!(began.elapsed() < Duration::from_secs(4), "it answered when the line came, not at the deadline");
        let began = Instant::now();
        let got = watch(&streams, &source, Some(got.cursor), Duration::from_millis(250), 10);
        assert!(got.lines.is_empty() && began.elapsed() >= Duration::from_millis(250), "it waits the whole time when nothing comes");
    }

    #[test]
    fn a_cursor_of_another_stream_says_lines_may_be_missed() {
        let (_, streams) = streams(1 << 20, Duration::from_secs(300));
        let source = FakeLog::default();
        let first = watch(&streams, &source, None, Duration::ZERO, 10);
        assert!(streams.stop("UDID"), "the stream ends");
        let got = watch(&streams, &source, Some(first.cursor), Duration::from_secs(5), 10);
        assert_eq!(source.started.borrow().len(), 2, "a new stream started");
        assert!(got.missed && got.lines.is_empty(), "answered at once, from the new stream's start");
        assert_ne!(got.cursor.stream, first.cursor.stream);
        let again = watch(&streams, &source, Some(got.cursor), Duration::ZERO, 10);
        assert!(!again.missed, "the new cursor is of the new stream");
        let ahead = Cursor { stream: got.cursor.stream, next: 99 };
        assert!(watch(&streams, &source, Some(ahead), Duration::ZERO, 10).missed, "a cursor ahead of the stream starts again");
    }

    #[test]
    fn a_watch_that_falls_behind_the_ring_is_told_so() {
        let cost = sim_core::log_stream::entry_cost(&line(T, "0"));
        let (_, streams) = streams(cost * 2, Duration::from_secs(300));
        let source = FakeLog::default();
        let first = watch(&streams, &source, None, Duration::ZERO, 10);
        source.started.borrow()[0].write(HEADER);
        for i in 0..5 {
            source.started.borrow()[0].write(&line(T + i, &i.to_string()));
        }
        until(|| last_kept(&streams) == Some(line(T + 4, "4")));
        let got = watch(&streams, &source, Some(first.cursor), Duration::ZERO, 10);
        assert!(got.missed, "three lines were dropped unread");
        assert_eq!(got.lines, [line(T + 3, "3"), line(T + 4, "4")]);
    }

    #[test]
    fn a_stream_ids_never_repeat() {
        let (_, streams) = streams(1 << 20, Duration::from_secs(300));
        let ids: Vec<u64> = (0..3).map(|_| streams.next_id(T)).collect();
        assert!(ids[0] < ids[1] && ids[1] < ids[2], "{ids:?}");
        assert_eq!(ids[0], u64::try_from(T).expect("positive"));
    }

    #[test]
    fn watch_options_are_checked() {
        use serde_json::json;
        let o = WatchOptions::parse(&json!({})).expect("none");
        assert!(o.cursor.is_none() && o.wait.is_zero());
        let c = Cursor { stream: 3, next: 4 };
        let o = WatchOptions::parse(&json!({"cursor": c.encode(), "wait_ms": 1_000_000})).expect("ok");
        assert_eq!((o.cursor, o.wait), (Some(c), WATCH_MAX_WAIT));
        assert!(WatchOptions::parse(&json!({"cursor": 5})).is_err());
        assert!(WatchOptions::parse(&json!({"cursor": "l1|x"})).expect_err("android's").contains("iOS"));
        assert!(WatchOptions::parse(&json!({"wait_ms": -1})).is_err());
        for name in ["bundle_id", "tag", "min_level"] {
            let err = WatchOptions::parse(&json!({name: "x"})).expect_err(name);
            assert!(err.contains(&format!("`{name}`")), "{err}");
        }
        assert!(WatchOptions::parse(&json!({"bundle_id": null, "tag": null})).is_ok(), "null is not given");
        let got = Watched { cursor: c, lines: vec!["a".into()], more: true, missed: true };
        assert_eq!(watch_answer(got), json!({"cursor": c.encode(), "lines": ["a"], "more": true, "missed": true}));
        let got = Watched { cursor: c, lines: vec![], more: false, missed: false };
        assert_eq!(watch_answer(got), json!({"cursor": c.encode(), "lines": []}));
    }
}
