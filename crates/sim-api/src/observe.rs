//! `observe` and `watch` (#2121): every window of a device with its accessibility tree, in the
//! observe/watch wire format v1 (`docs/observe.md`), read by the device's resident reader (#2104 on
//! Android; iOS's is #2118 and answers `unsupported` until it lands).
//!
//! - **`observe {device}`** is one read, answered as an observe frame. It always reads: a watcher
//!   recovering from a refused diff calls `watch` without a cursor, not `observe` (whose `seq` isn't
//!   the feed's).
//! - **`watch {device, cursor?, wait_ms?, stop?}`** is a cursor long poll, as `prefs_watch` is: the
//!   first call starts (or joins) the device's feed in this (long-running) process and answers
//!   `{cursor, frames: [observe frame]}`; a call with the cursor answers the diff frames after it,
//!   oldest first, waiting up to `wait_ms` (at most 60000) for one. A cursor the feed no longer
//!   holds (another feed's, or one from before a reset, or one whose diffs were dropped) answers
//!   `reset: true` with the whole frame as of now. A feed's thread takes the reader's diffs into a
//!   ring of at most 16 MiB; one nobody reads for 5 minutes ends on its own and lets go of the
//!   reader's connection, and `stop: true` with a cursor ends it at once. `ended: true` says the
//!   feed has ended, with `error` saying why when the reader failed.
//!
//! No fallbacks: when the reader can't run, both answer an error whose message starts with a code
//! and a colon, `docs/observe.md` "Errors": `busy`, `not_booted`, `not_built`, `unsupported` or
//! `extract`. A reader is a [`Reader`]; the tests drive the feed with a fake one.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_android::Android;
use sim_core::a11y::wire::Frame;
use sim_core::platform::Platform;

use crate::params::opt_bool;

/// The methods this module serves.
pub(crate) const METHODS: &[&str] = &["observe", "watch"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// The longest `watch` waits for a change (`docs/observe.md` "Watching").
pub const MAX_WAIT: Duration = Duration::from_secs(60);

/// How long a feed nobody reads keeps running.
const FEED_IDLE: Duration = Duration::from_secs(300);

/// The bytes of diffs a feed keeps for callers that are behind; past it the oldest go, and a
/// caller behind them is reset.
const FEED_BYTES: usize = 16 << 20;

/// The most feeds one process runs at once (each has a thread and a reader connection).
pub const MAX_FEEDS: usize = 64;

/// How often a feed's thread wakes to see whether it has ended or gone idle.
const TICK: Duration = Duration::from_millis(250);

/// The error codes of `docs/observe.md` "Errors".
pub mod code {
    pub const BUSY: &str = "busy";
    pub const NOT_BOOTED: &str = "not_booted";
    pub const NOT_BUILT: &str = "not_built";
    pub const UNSUPPORTED: &str = "unsupported";
    pub const EXTRACT: &str = "extract";
    pub const ALL: [&str; 5] = [BUSY, NOT_BOOTED, NOT_BUILT, UNSUPPORTED, EXTRACT];
}

/// `why` as an error with `code`, unless it already starts with one.
pub fn coded(code: &str, why: impl Into<String>) -> String {
    let why = why.into();
    if code::ALL.iter().any(|c| why.strip_prefix(c).is_some_and(|rest| rest.starts_with(": "))) {
        return why;
    }
    format!("{code}: {why}")
}

/// A reader's own failure as a coded error: another UiAutomation client holding the connection is
/// `busy`, a device below the reader's API level `unsupported`, anything else `extract`.
pub fn reader_error(why: String) -> String {
    let code = if why.contains("another UiAutomation client holds") || why.contains("(busy)") {
        code::BUSY
    } else if why.contains("the UI server needs API") {
        code::UNSUPPORTED
    } else {
        code::EXTRACT
    };
    coded(code, why)
}

/// What a [`Stream`] gives next.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// A diff frame (already applied to [`Stream::frame`]).
    Diff(Value),
    /// [`Stream::frame`] was replaced whole: diffs before it don't lead to it.
    Reset,
}

/// A device's reader.
pub trait Reader: Send {
    /// One observe frame of every window.
    fn observe(&mut self, device: &str) -> Result<Value, String>;
    /// A watch: the frame now, then each change.
    fn watch(&mut self, device: &str) -> Result<Box<dyn Stream>, String>;
}

/// A running watch.
pub trait Stream: Send {
    /// The whole frame as of the last change.
    fn frame(&self) -> &Frame;
    /// The next change within `timeout`; `None` when nothing changed. An error ends the watch.
    fn next(&mut self, timeout: Duration) -> Result<Option<Change>, String>;
}

/// The reader of a platform that has none yet: every call says so.
pub struct Unavailable {
    pub why: &'static str,
}

/// iOS's: its reader is #2118.
pub const IOS_NOT_YET: &str = "observe and watch aren't on iOS devices yet: their reader, an in-device accessibility helper, is #2118";

impl Reader for Unavailable {
    fn observe(&mut self, _: &str) -> Result<Value, String> {
        Err(coded(code::UNSUPPORTED, self.why))
    }

    fn watch(&mut self, _: &str) -> Result<Box<dyn Stream>, String> {
        Err(coded(code::UNSUPPORTED, self.why))
    }
}

/// Android's reader: simee's UiAutomation server (`sim_android::ui`), started on first use.
#[derive(Default)]
pub struct AndroidReader {
    android: Option<Android>,
}

impl AndroidReader {
    pub fn with(android: Android) -> AndroidReader {
        AndroidReader { android: Some(android) }
    }

    /// adb for a running `device` and the SDK, after the reader's dex is built: `not_booted` and
    /// `not_built` say why not.
    fn ready(&mut self, device: &str) -> Result<(sim_android::apps::Adb, Option<PathBuf>), String> {
        let android = self.android.get_or_insert_with(Android::from_env);
        let d = android.device(device)?;
        if d.running.is_none() {
            return Err(coded(code::NOT_BOOTED, format!("{} isn't running; boot it first", d.info.name)));
        }
        let adb = d.adb(android).map_err(|e| coded(code::NOT_BOOTED, e))?;
        let sdk = android.env.sdk_root.clone();
        sim_android::ui::dex(sdk.as_deref()).map_err(|e| coded(code::NOT_BUILT, format!("the UI server's dex can't be built: {e}")))?;
        Ok((adb, sdk))
    }
}

impl Reader for AndroidReader {
    fn observe(&mut self, device: &str) -> Result<Value, String> {
        let (adb, sdk) = self.ready(device)?;
        adb.ui_start(sdk.as_deref()).map_err(reader_error)?;
        adb.ui_connect().and_then(|mut c| c.observe_value()).map_err(reader_error)
    }

    fn watch(&mut self, device: &str) -> Result<Box<dyn Stream>, String> {
        let (adb, sdk) = self.ready(device)?;
        let watch = adb.watch(sdk.as_deref()).map_err(reader_error)?;
        Ok(Box::new(AndroidStream(watch)))
    }
}

struct AndroidStream(sim_android::ui::Watch);

impl Stream for AndroidStream {
    fn frame(&self) -> &Frame {
        self.0.frame()
    }

    fn next(&mut self, timeout: Duration) -> Result<Option<Change>, String> {
        use sim_android::ui::Update;
        match self.0.next(timeout).map_err(reader_error)? {
            None => Ok(None),
            Some(Update::Diff(d)) => {
                serde_json::to_value(&*d).map(|v| Some(Change::Diff(v))).map_err(|e| coded(code::EXTRACT, e.to_string()))
            }
            Some(Update::Reset(_)) => Ok(Some(Change::Reset)),
        }
    }
}

/// Each platform's reader, per connection.
pub struct Session {
    pub(crate) ios: Box<dyn Reader>,
    pub(crate) android: Box<dyn Reader>,
}

impl Default for Session {
    fn default() -> Session {
        Session { ios: Box::new(Unavailable { why: IOS_NOT_YET }), android: Box::new(AndroidReader::default()) }
    }
}

impl Session {
    /// A session whose Android reader uses this SDK and AVD home instead of the environment's.
    pub fn with_android(android: Android) -> Session {
        Session { android: Box::new(AndroidReader::with(android)), ..Session::default() }
    }

    pub(crate) fn reader(&mut self, platform: Platform) -> &mut dyn Reader {
        match platform {
            Platform::Ios => &mut *self.ios,
            Platform::Android => &mut *self.android,
        }
    }
}

/// `watch`'s parameters, checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchArgs {
    pub cursor: Option<String>,
    pub wait: Duration,
    pub stop: bool,
}

/// Reads `cursor?`, `wait_ms?` (at most [`MAX_WAIT`]) and `stop?`.
pub fn watch_args(p: &Value) -> Result<WatchArgs, String> {
    let cursor = match p.get("cursor") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => return Err("`cursor` is empty: pass the one `watch` answered, or none".into()),
        Some(Value::String(s)) => Some(s.clone()),
        Some(other) => return Err(format!("`cursor` must be a string, not {other}")),
    };
    let wait = match p.get("wait_ms") {
        None | Some(Value::Null) => Duration::ZERO,
        Some(v) => Duration::from_millis(v.as_u64().ok_or_else(|| format!("`wait_ms` must be a whole number of milliseconds, not {v}"))?),
    };
    let stop = opt_bool(p, "stop")?.unwrap_or(false);
    if stop && cursor.is_none() {
        return Err("`stop` needs the `cursor` of the feed to stop".into());
    }
    Ok(WatchArgs { cursor, wait: wait.min(MAX_WAIT), stop })
}

/// Runs `observe` or `watch` on the `platform` device `device` (resolved by the dispatcher).
pub(crate) fn call(reader: &mut dyn Reader, platform: Platform, device: &str, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "observe" => reader.observe(device),
        "watch" => {
            let args = watch_args(p)?;
            let feed_id = args.cursor.as_deref().and_then(parse_cursor).map(|(id, _)| id);
            let key = FeedKey { platform, device: device.to_owned() };
            if args.stop {
                with_feeds(&FEEDS, |f| f.stop(&key, feed_id));
                return Ok(json!({"cursor": args.cursor, "frames": [], "ended": true}));
            }
            let feed = feed_for(&FEEDS, key, feed_id, || reader.watch(device))?;
            Ok(feed.poll(args.cursor.as_deref(), args.wait))
        }
        other => Err(format!("`{other}` isn't an observe method")),
    }
}

static FEEDS: Mutex<Option<Feeds>> = Mutex::new(None);

/// Feed ids: a per-process start, so a cursor from another process's feed doesn't name one here.
static NEXT_FEED: AtomicU64 = AtomicU64::new(0);

fn next_feed_id() -> u64 {
    if NEXT_FEED.load(Ordering::Relaxed) == 0 {
        let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        let seed = (u64::from(std::process::id()) << 32 | u64::from(ns)) & 0x7fff_ffff_ffff_0000 | 1;
        let _ = NEXT_FEED.compare_exchange(0, seed, Ordering::Relaxed, Ordering::Relaxed);
    }
    NEXT_FEED.fetch_add(1, Ordering::Relaxed)
}

fn with_feeds<T>(feeds: &Mutex<Option<Feeds>>, f: impl FnOnce(&mut Feeds) -> T) -> T {
    let mut guard = feeds.lock().unwrap_or_else(PoisonError::into_inner);
    f(guard.get_or_insert_with(|| Feeds::new(FEED_BYTES, FEED_IDLE, MAX_FEEDS)))
}

/// The feed for `key`, started with `start` when there is none. `start` (the reader's `watch`,
/// which may start the reader on the device) runs without the lock; when two calls start the same
/// feed at once, the first one in is kept and the other's stream is dropped.
fn feed_for(
    feeds: &Mutex<Option<Feeds>>,
    key: FeedKey,
    id: Option<u64>,
    start: impl FnOnce() -> Result<Box<dyn Stream>, String>,
) -> Result<Arc<Feed>, String> {
    if let Some(feed) = with_feeds(feeds, |f| f.find(&key, id))? {
        return Ok(feed);
    }
    let stream = start()?;
    with_feeds(feeds, |f| f.insert(key, id, stream))
}

/// What a feed follows: one device.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FeedKey {
    platform: Platform,
    device: String,
}

/// The feeds of this process, one per device.
struct Feeds {
    feeds: HashMap<FeedKey, Arc<Feed>>,
    capacity: usize,
    idle: Duration,
    most: usize,
}

impl Feeds {
    fn new(capacity: usize, idle: Duration, most: usize) -> Feeds {
        Feeds { feeds: HashMap::new(), capacity, idle, most }
    }

    /// The feed for `key` a caller gets: a running one, or an ended one when the caller holds its
    /// cursor (it reads that it ended, and why). `None`: start one, refused when `most` run.
    fn find(&mut self, key: &FeedKey, id: Option<u64>) -> Result<Option<Arc<Feed>>, String> {
        let idle = self.idle;
        self.feeds.retain(|_, feed| {
            let state = feed.state();
            !state.ended || state.used.elapsed() < idle
        });
        if let Some(feed) = self.feeds.get(key) {
            let mut state = feed.state();
            if !state.ended || id == Some(feed.id) {
                state.used = Instant::now();
                drop(state);
                return Ok(Some(feed.clone()));
            }
        }
        let running = self.feeds.values().filter(|feed| !feed.state().ended).count();
        if running >= self.most {
            return Err(format!(
                "{running} watch feeds are running in this process, the most it runs: poll one with its cursor, stop one, or let \
                 one end (a feed nobody reads stops after 5 minutes)"
            ));
        }
        Ok(None)
    }

    /// Ends the feed for `key` if it is feed `id` (a stale cursor never stops a newer feed).
    fn stop(&mut self, key: &FeedKey, id: Option<u64>) -> bool {
        let Some(feed) = self.feeds.get(key).filter(|feed| Some(feed.id) == id) else { return false };
        feed.end(None);
        self.feeds.remove(key);
        true
    }

    fn insert(&mut self, key: FeedKey, id: Option<u64>, stream: Box<dyn Stream>) -> Result<Arc<Feed>, String> {
        if let Some(feed) = self.find(&key, id)? {
            return Ok(feed);
        }
        let feed = Feed::start(stream, self.capacity, self.idle)?;
        self.feeds.insert(key, feed.clone());
        Ok(feed)
    }
}

/// One device's feed: its thread owns the reader's stream and takes each change into `state`;
/// callers read from there and wait on `changed`.
struct Feed {
    id: u64,
    state: Mutex<FeedState>,
    changed: Condvar,
}

struct FeedState {
    /// The whole frame as of `head`.
    frame: Frame,
    /// Each kept diff with its position (base + 1, base + 2, ...) and size, oldest first.
    diffs: VecDeque<(u64, usize, Value)>,
    bytes: usize,
    capacity: usize,
    /// The position of the last change (a diff or a reset).
    head: u64,
    /// The position of the last reset: a cursor before it can't be brought forward by diffs.
    base: u64,
    used: Instant,
    waiting: usize,
    /// The reader failed, `stop` ended it, or nobody read it for the idle time.
    ended: bool,
    /// Why the reader's watch failed, when it did.
    error: Option<String>,
}

impl FeedState {
    fn push(&mut self, diff: Value, frame: Frame) {
        let size = serde_json::to_vec(&diff).map_or(0, |b| b.len());
        self.head += 1;
        self.bytes += size;
        self.diffs.push_back((self.head, size, diff));
        while self.bytes > self.capacity {
            let Some((_, size, _)) = self.diffs.pop_front() else { break };
            self.bytes -= size;
        }
        self.frame = frame;
    }

    fn reset(&mut self, frame: Frame) {
        self.head += 1;
        self.base = self.head;
        self.diffs.clear();
        self.bytes = 0;
        self.frame = frame;
    }

    /// Whether diffs can bring a caller at `at` to `head`: none before it were dropped and no
    /// reset came after it.
    fn reaches(&self, at: u64) -> bool {
        at >= self.base && (at == self.head || self.diffs.front().is_some_and(|(seq, ..)| *seq <= at + 1))
    }
}

impl Feed {
    fn start(stream: Box<dyn Stream>, capacity: usize, idle: Duration) -> Result<Arc<Feed>, String> {
        let state = FeedState {
            frame: stream.frame().clone(),
            diffs: VecDeque::new(),
            bytes: 0,
            capacity,
            head: 0,
            base: 0,
            used: Instant::now(),
            waiting: 0,
            ended: false,
            error: None,
        };
        let feed = Arc::new(Feed { id: next_feed_id(), state: Mutex::new(state), changed: Condvar::new() });
        let reading = feed.clone();
        std::thread::Builder::new()
            .name("simee-watch-feed".into())
            // The stream drops when the thread ends, which closes the reader's connection.
            .spawn(move || reading.run(stream, idle))
            .map_err(|e| format!("can't start a watch feed: {e}"))?;
        Ok(feed)
    }

    fn state(&self) -> MutexGuard<'_, FeedState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ends the feed: kept diffs go, waiting callers get `ended` (with `error` when given).
    fn end(&self, error: Option<String>) {
        let mut state = self.state();
        state.ended = true;
        state.error = state.error.take().or(error);
        state.diffs.clear();
        state.bytes = 0;
        drop(state);
        self.changed.notify_all();
    }

    /// The feed's thread: takes each change from the stream, and ends the feed when the stream
    /// fails, `stop` ended it, or nobody has read (or waited on) it for `idle`.
    fn run(&self, mut stream: Box<dyn Stream>, idle: Duration) {
        let tick = TICK.min(idle / 4).max(Duration::from_millis(5));
        loop {
            let got = stream.next(tick);
            let mut state = self.state();
            if state.ended {
                return;
            }
            let mut wake = true;
            match got {
                Ok(Some(Change::Diff(diff))) => state.push(diff, stream.frame().clone()),
                Ok(Some(Change::Reset)) => state.reset(stream.frame().clone()),
                Ok(None) => wake = false,
                Err(e) => {
                    state.ended = true;
                    state.error = Some(e);
                    state.diffs.clear();
                    state.bytes = 0;
                }
            }
            if !state.ended && state.waiting == 0 && state.used.elapsed() >= idle {
                state.ended = true;
                state.diffs.clear();
                state.bytes = 0;
                wake = true;
            }
            let ended = state.ended;
            drop(state);
            if wake {
                self.changed.notify_all();
            }
            if ended {
                return;
            }
        }
    }

    /// The answer to one `watch` call (`docs/observe.md` "Watching").
    fn poll(&self, cursor: Option<&str>, wait: Duration) -> Value {
        let mut state = self.state();
        state.used = Instant::now();
        let id = self.id;
        let answer = |state: &FeedState, frames: Vec<Value>, reset: bool| {
            let mut out = json!({"cursor": format!("{id}:{}", state.head), "frames": frames});
            if reset {
                out["reset"] = true.into();
            }
            if state.ended {
                out["ended"] = true.into();
                if let Some(e) = &state.error {
                    out["error"] = e.clone().into();
                }
            }
            out
        };
        let whole = |state: &FeedState| vec![state.frame.to_value()];
        let at = match cursor.map(parse_cursor) {
            None => return answer(&state, whole(&state), false),
            Some(Some((feed, at))) if feed == id && at <= state.head => at,
            Some(_) => return answer(&state, whole(&state), true),
        };
        if state.head == at && !state.ended && !wait.is_zero() {
            let deadline = Instant::now() + wait;
            state.waiting += 1;
            while state.head == at && !state.ended {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                state = self.changed.wait_timeout(state, left).unwrap_or_else(PoisonError::into_inner).0;
            }
            state.waiting -= 1;
            state.used = Instant::now();
        }
        if state.ended && state.head != at {
            // What it kept went when it ended: nothing after `at` is left to give.
            return answer(&state, Vec::new(), false);
        }
        if !state.reaches(at) {
            return answer(&state, whole(&state), true);
        }
        let frames = state.diffs.iter().filter(|(seq, ..)| *seq > at).map(|(.., d)| d.clone()).collect();
        answer(&state, frames, false)
    }
}

/// `<feed>:<position>`.
fn parse_cursor(cursor: &str) -> Option<(u64, u64)> {
    let (id, at) = cursor.split_once(':')?;
    Some((id.parse().ok()?, at.parse().ok()?))
}

#[cfg(test)]
mod tests;
