//! Change notifications. The API has nothing to subscribe to, so a watcher re-reads what it was
//! asked to watch and speaks up when it differs: the same read a client would do, without the
//! client polling. Each kind of resource is re-read at its own pace, which is also the most
//! often it can be announced: a screen once a second by default (up to 30 with `SIMEE_MCP_SCREEN_FPS`), logs and requests once a second, a process list
//! every couple of seconds, so a burst of changes is one notification with the latest state.
//!
//! App preferences are the exception: the API keeps a feed of their changes (`prefs_watch`), so a
//! subscribed store is watched through it, polled once a second without waiting (the thread is
//! shared), and re-read only when the feed can't be had or has to start again. A feed is shared by
//! every reader in the process, so the subscriptions to a store are counted across watchers
//! ([`Holds`]) and the last one to go stops its feed, instead of leaving it to idle out. They are
//! counted by the feed itself, not the URI: the API keys a feed by the resolved device, so
//! `booted` and the device's UDID naming one store share it.
//!
//! A database query (`simee://devices/{device}/db/…`) is polled through its change token: each
//! second `db_query` with `if_changed` stamps the database's files on the device (a few `stat`s)
//! and runs the query only when the app committed since; the query's rows, not the token, decide
//! whether it is announced, so a commit to another table says nothing.
//!
//! A device's failures and performance (`simee://devices/{device}/failures`, `…/perf`) and an app's
//! SDK events are followed by the cursor of their own feed (`failures_watch`, `perf_watch`,
//! `sdk_events`), as the broker's sessions are (`session_watch`), never waiting, so nothing between two polls is missed. The first two keep their
//! cursor through a poll that fails: what happened while the device couldn't be read is announced
//! when it can.
//!
//! A watcher runs only while something is subscribed (a connection with no subscriptions has no
//! thread and makes no reads), sleeps until its next read is due, and stops when dropped.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::backend::Backend;
use crate::resources::{self, Target};

/// The environment variable that sets how often a subscribed screen is read, in frames a second.
pub const SCREEN_FPS_ENV: &str = "SIMEE_MCP_SCREEN_FPS";
/// The most screen frames a second a subscription can ask for.
const MAX_SCREEN_FPS: f64 = 30.0;

/// How often each kind of resource is re-read while subscribed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pace {
    /// A screen or screenshot: the most often `updated` is sent for one. Default 1 s.
    pub screen: Duration,
    /// Logs and a device's requests, which are batched: everything since the last notification is one.
    pub logs: Duration,
    /// The device list, and so `list_changed`.
    pub state: Duration,
    /// Everything else: a device's info, apps, processes, failures (a poll of Android's reads the
    /// guest several times), and preferences whose feed can't be had.
    /// (Preferences with a feed are polled at the `logs` pace: a poll reads no device.)
    pub slow: Duration,
}

impl Default for Pace {
    fn default() -> Pace {
        Pace { screen: Duration::from_secs(1), logs: Duration::from_secs(1), state: Duration::from_secs(1), slow: Duration::from_secs(2) }
    }
}

impl Pace {
    /// Every kind at `every` (tests, and the old once-a-second rhythm).
    pub fn uniform(every: Duration) -> Pace {
        Pace { screen: every, logs: every, state: every, slow: every }
    }

    /// The default pace with the screen's set by `SIMEE_MCP_SCREEN_FPS` (frames a second, above 0
    /// and at most 30) when it is.
    pub fn from_env() -> Result<Pace, String> {
        match std::env::var(SCREEN_FPS_ENV) {
            Ok(v) => Pace::with_screen_fps(&v),
            Err(_) => Ok(Pace::default()),
        }
    }

    /// [`Pace::default`] with the screen at `fps` frames a second.
    pub fn with_screen_fps(fps: &str) -> Result<Pace, String> {
        let n: f64 = fps.trim().parse().map_err(|_| format!("{SCREEN_FPS_ENV}={fps}: expected a number of frames a second"))?;
        if !(n > 0.0 && n <= MAX_SCREEN_FPS) {
            return Err(format!("{SCREEN_FPS_ENV}={fps}: frames a second must be above 0 and at most {MAX_SCREEN_FPS}"));
        }
        Ok(Pace { screen: Duration::from_secs_f64(1.0 / n), ..Pace::default() })
    }

    fn of(&self, uri: &str) -> Duration {
        match resources::parse(uri) {
            Some(Target::Screen(_) | Target::Screenshot(_)) => self.screen,
            Some(
                Target::Logs(_)
                | Target::Network(_)
                | Target::NetworkPart(..)
                | Target::NetworkStats(_)
                | Target::Db(_)
                | Target::Tree(_)
                | Target::Perf(_)
                | Target::Sessions(_),
            ) => self.logs,
            Some(Target::Devices) => self.state,
            _ => self.slow,
        }
    }
}

/// Sends one notification: its method and params.
pub type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// What to watch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Spec {
    /// Resources whose contents to watch (`notifications/resources/updated`).
    pub uris: Vec<String>,
    /// Whether to watch the list of resources (`notifications/resources/list_changed`), which
    /// changes when a device appears, disappears or starts or stops running.
    pub list_changed: bool,
}

/// What the resource list depends on: each device and whether it is running.
fn list_fingerprint(backend: &dyn Backend) -> Option<u64> {
    // Brief: this runs every second or two, and the rest of a row takes a look at each device.
    let devices = backend.call("devices", &json!({"brief": true})).ok()?;
    let rows: Vec<String> = devices.as_array()?.iter().map(|d| format!("{}={}", d["udid"], d["state"])).collect();
    Some(hash_str(&rows.join(",")))
}

fn hash_str(text: &str) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// One thing being watched: when it is next read, and what the last read of it was (`None`
/// before the first, the baseline, which announces nothing).
struct Item {
    /// The resource's URI in its one spelling; `None` for the resource list.
    uri: Option<String>,
    /// The spellings it was subscribed under, each announced when it changes.
    names: Vec<String>,
    period: Duration,
    due: Instant,
    seen: Option<Option<u64>>,
    /// A network feed's newest `seq` seen; `None` until read, and again while it can't be.
    cursor: Option<crate::resources::Cursor>,
    /// A preferences resource's `prefs_watch` cursor; `None` until its feed starts, and again
    /// once it ends or can't be polled (each read then re-reads the store and tries again).
    feed: Option<String>,
    /// The cursor of a resource followed through a [`resources::CursorFeed`]; `None` until its first
    /// read, and again while an SDK log can't be read.
    feed_cursor: Option<String>,
    /// The feed told of a change since the store was last read, so that read is no baseline: the
    /// next re-read announces, with a reset, whatever it finds.
    fed: bool,
    /// The feed this item holds in [`Holds`] (the id its cursor carries), while it has one.
    held: Option<u64>,
    /// A database resource's change token from its last read; `None` until read, and again while
    /// it can't be (each poll then queries).
    token: Option<String>,
}

/// How many subscriptions in this process follow each preferences feed, across watchers
/// (connections): a feed is shared, so only the last subscription to go stops it.
///
/// A hold is on the feed, by the id its cursors carry, not on the URI: the API keeps one feed per
/// resolved (device, app, store), so subscriptions naming the device differently (`booted`, a
/// name, the UDID) poll one feed and count as holds on it.
#[derive(Default)]
pub struct Holds(Mutex<HashMap<u64, usize>>);

impl Holds {
    fn take(&self, feed: u64) {
        *lock(&self.0).entry(feed).or_default() += 1;
    }

    /// Lets one go; true when it was the last.
    fn release(&self, feed: u64) -> bool {
        let mut holds = lock(&self.0);
        let Some(n) = holds.get_mut(&feed) else { return true };
        *n = n.saturating_sub(1);
        if *n > 0 {
            return false;
        }
        holds.remove(&feed);
        true
    }

    /// Whether anything holds `feed`.
    fn held(&self, feed: u64) -> bool {
        lock(&self.0).contains_key(&feed)
    }
}

/// The feed a `prefs_watch` cursor belongs to: the API's cursors are `<feed>:<seq>`.
fn feed_of(cursor: &str) -> Option<u64> {
    cursor.split_once(':')?.0.parse().ok()
}

/// Points `item`'s hold at the feed its cursor now names: a feed that restarted or ended is let go
/// (it is gone, so there is nothing to stop) and the new one taken.
fn hold_feed(holds: &Holds, item: &mut Item) {
    let now = item.feed.as_deref().and_then(feed_of);
    if now == item.held {
        return;
    }
    if let Some(old) = item.held.take() {
        holds.release(old);
    }
    if let Some(feed) = now {
        holds.take(feed);
    }
    item.held = now;
}

/// The process's [`Holds`], which every watcher's schedule shares.
static HOLDS: LazyLock<Arc<Holds>> = LazyLock::new(Arc::default);

/// What is watched and when each is next read, apart from any thread or clock: the schedule is
/// driven by the `clock` it is given, so a test can step through seconds in no time.
pub struct Schedule {
    pace: Pace,
    items: Vec<Item>,
    holds: Arc<Holds>,
    /// Feeds whose last subscription went, as (preferences URI, cursor, feed), to stop at the next
    /// [`Schedule::flush`] unless something took them up in between.
    stops: Vec<(String, String, u64)>,
}

impl Schedule {
    pub fn new(pace: Pace) -> Schedule {
        Schedule::with_holds(pace, HOLDS.clone())
    }

    /// A schedule counting its preferences subscriptions in `holds` rather than the process's.
    pub fn with_holds(pace: Pace, holds: Arc<Holds>) -> Schedule {
        Schedule { pace, items: Vec::new(), holds, stops: Vec::new() }
    }

    /// Stops the feeds whose last subscription went (`prefs_watch` with `stop`), so they don't
    /// idle on and count against the process's most feeds. A feed another subscription took up
    /// since its last one went (a subscriber arriving between the release and this) keeps running.
    pub fn flush(&mut self, backend: &dyn Backend) {
        for (uri, cursor, feed) in self.stops.drain(..) {
            if self.holds.held(feed) {
                continue;
            }
            if let Some(Target::Prefs { device, bundle_id, store }) = resources::parse(&uri) {
                resources::prefs_stop(backend, &device, &bundle_id, store.as_deref(), &cursor);
            }
        }
    }

    /// Watches `spec` from `now` on. What was already watched keeps its schedule and its last
    /// read (a change since is still announced); what is new is read at once, as its baseline;
    /// what is gone is forgotten.
    pub fn set(&mut self, spec: &Spec, now: Instant) {
        // Spellings of one resource are one item, read once.
        let mut wanted: Vec<(Option<String>, Vec<String>)> = Vec::new();
        for name in &spec.uris {
            let key = resources::spelling(name).unwrap_or_else(|| name.clone());
            match wanted.iter_mut().find(|(k, _)| k.as_deref() == Some(key.as_str())) {
                Some((_, names)) if names.contains(name) => {}
                Some((_, names)) => names.push(name.clone()),
                None => wanted.push((Some(key), vec![name.clone()])),
            }
        }
        if spec.list_changed {
            wanted.push((None, Vec::new()));
        }
        let (holds, stops) = (&self.holds, &mut self.stops);
        self.items.retain_mut(|item| {
            if wanted.iter().any(|(key, _)| *key == item.uri) {
                return true;
            }
            if let Some(feed) = item.held.take()
                && holds.release(feed)
                && let (Some(uri), Some(cursor)) = (item.uri.as_deref(), item.feed.take())
            {
                stops.push((uri.to_owned(), cursor, feed));
            }
            false
        });
        for (key, names) in wanted {
            if let Some(item) = self.items.iter_mut().find(|item| item.uri == key) {
                item.names = names;
                continue;
            }
            let period = key.as_deref().map_or(self.pace.state, |u| self.pace.of(u));
            self.items.push(Item {
                uri: key,
                names,
                period,
                due: now,
                seen: None,
                cursor: None,
                feed: None,
                feed_cursor: None,
                fed: false,
                held: None,
                token: None,
            });
        }
    }

    /// When something is next due, or `None` when nothing is watched.
    pub fn next_due(&self) -> Option<Instant> {
        self.items.iter().map(|item| item.due).min()
    }

    /// Reads what is due, calling `emit` for each change. Each read is followed by one period
    /// measured from its end, so a slow read lowers the rate instead of piling up.
    pub fn step(&mut self, clock: &dyn Fn() -> Instant, backend: &dyn Backend, emit: &mut dyn FnMut(&str, Value)) {
        self.flush(backend);
        let now = clock();
        let pace = self.pace;
        let holds = &self.holds;
        for item in self.items.iter_mut().filter(|item| item.due <= now) {
            let target = item.uri.as_deref().and_then(resources::parse);
            let mut reset = false;
            let changed = if let Some(Target::Prefs { device, bundle_id, store }) = &target {
                let (changed, was_reset) = prefs_step(item, backend, device, bundle_id, store.as_deref());
                hold_feed(holds, item);
                reset = was_reset;
                changed
            } else if let Some(feed) = target.as_ref().and_then(resources::cursor_feed) {
                // By cursor, so what comes past the first page still announces.
                let polled = resources::cursor_poll(backend, feed, item.feed_cursor.as_deref());
                item.feed_cursor = polled.as_ref().and_then(|p| p.cursor.clone());
                reset = polled.as_ref().is_some_and(|p| p.reset);
                polled.is_some_and(|p| p.changed)
            } else if let Some((device, part)) = target.as_ref().and_then(resources::feed) {
                // Only a request logged after the last one seen is a change: inspection turning on
                // or off, and the log aging, say nothing. Unreadable drops the cursor, so the
                // log read when it comes back is a new baseline.
                let polled = resources::network_poll(backend, device, part, item.cursor);
                item.cursor = polled.map(|(cursor, _)| cursor);
                reset = polled.is_some_and(|(_, change)| change == resources::Change::Reset);
                polled.is_some_and(|(_, change)| change.changed())
            } else if let Some(Target::Db(q)) = &target {
                db_step(item, backend, q)
            } else {
                let print = match &item.uri {
                    Some(uri) => resources::fingerprint(backend, uri),
                    None => list_fingerprint(backend),
                };
                let changed = item.seen.is_some_and(|before| before != print);
                item.seen = Some(print);
                changed
            };
            if changed {
                if item.uri.is_none() {
                    emit("notifications/resources/list_changed", json!({}));
                }
                for name in &item.names {
                    let params = if reset { json!({"uri": name, "_meta": {"simee/reset": true}}) } else { json!({"uri": name}) };
                    emit("notifications/resources/updated", params);
                }
            }
            let followed = item.feed.is_some() || (item.feed_cursor.is_some() && matches!(target, Some(Target::SdkEvents { .. })));
            let period = if followed { pace.logs } else { item.period };
            item.due = clock() + period;
        }
    }
}

/// One read of a preferences resource: `(changed, reset)`. With a feed, a poll of it, which reads
/// nothing on the device. Without one (the first read, or the feed ended or can't be had) it starts
/// one and then re-reads the store, so a change lands in the read or in the feed and is never lost
/// in between; the read is compared with the last, so a feed that can't be had (a platform with
/// none, the feeds' limit) falls back to re-reading at the slow pace. A change the feed told of
/// since the last read leaves that read stale, so the re-read after it is a fresh baseline:
/// announced with a reset whatever it finds (a change back to the old value is still a change).
fn prefs_step(item: &mut Item, backend: &dyn Backend, device: &str, bundle_id: &str, store: Option<&str>) -> (bool, bool) {
    if let Some(cursor) = item.feed.take()
        && let Some(polled) = resources::prefs_poll(backend, device, bundle_id, store, Some(&cursor))
    {
        item.feed = polled.cursor;
        item.fed |= polled.changed;
        return (polled.changed, polled.reset);
    }
    item.feed = resources::prefs_poll(backend, device, bundle_id, store, None).and_then(|polled| polled.cursor);
    let print = item.uri.as_deref().and_then(|uri| resources::fingerprint(backend, uri));
    let stale = std::mem::take(&mut item.fed) && item.seen.is_some();
    let changed = stale || item.seen.is_some_and(|before| before != print);
    item.seen = Some(print);
    (changed, stale)
}

/// One poll of a database resource: whether its query's rows changed. An unchanged token is no
/// change and reads nothing; a read is compared with the last by its rows; a failed one drops the
/// token (the next poll queries) and counts as a state, as any unreadable resource does.
fn db_step(item: &mut Item, backend: &dyn Backend, q: &resources::DbQuery) -> bool {
    let print = match resources::db_poll(backend, q, item.token.as_deref()) {
        Some(resources::DbPoll::Unchanged) => return false,
        Some(resources::DbPoll::Read { print, token }) => {
            item.token = token;
            Some(print)
        }
        None => {
            item.token = None;
            None
        }
    };
    let changed = item.seen.is_some_and(|before| before != print);
    item.seen = Some(print);
    changed
}

impl Drop for Schedule {
    /// Lets go of its preferences subscriptions; their feeds are stopped only by a
    /// [`Schedule::flush`] (dropping one that holds feeds leaves them to idle out).
    fn drop(&mut self) {
        for feed in self.items.iter().filter_map(|item| item.held) {
            self.holds.release(feed);
        }
    }
}

struct Control {
    /// A new [`Spec`] for the thread to take up.
    spec: Option<Spec>,
    stop: bool,
}

struct Shared {
    control: Mutex<Control>,
    wake: Condvar,
    /// Set on drop, so a notification already on its way out is dropped too.
    stopped: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A running watcher; dropping it stops it.
pub struct Watcher {
    shared: Arc<Shared>,
}

impl Watcher {
    /// Watches `spec` instead of what it watched, keeping what is in both.
    pub fn update(&self, spec: Spec) {
        lock(&self.shared.control).spec = Some(spec);
        self.shared.wake.notify_one();
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Relaxed);
        lock(&self.shared.control).stop = true;
        self.shared.wake.notify_one();
    }
}

/// Starts watching `spec`, calling `emit` for each change at `pace`. The first read of each is
/// its baseline: nothing is sent for what is already there.
pub fn spawn(backend: Arc<dyn Backend>, spec: Spec, pace: Pace, emit: Emit) -> Watcher {
    let shared = Arc::new(Shared {
        control: Mutex::new(Control { spec: Some(spec), stop: false }),
        wake: Condvar::new(),
        stopped: AtomicBool::new(false),
    });
    let thread = shared.clone();
    let spawned = std::thread::Builder::new().name("simee-mcp-watch".into()).spawn(move || {
        let mut schedule = Schedule::new(pace);
        let mut send = |method: &str, params: Value| {
            if !thread.stopped.load(Ordering::Relaxed) {
                emit(method, params);
            }
        };
        loop {
            // Sleep until a read is due, waking early only to change what is watched or to stop.
            let mut control = lock(&thread.control);
            loop {
                if control.stop {
                    drop(control);
                    // The last subscriber of a feed stops it on the way out.
                    schedule.set(&Spec::default(), Instant::now());
                    schedule.flush(&*backend);
                    return;
                }
                if let Some(spec) = control.spec.take() {
                    schedule.set(&spec, Instant::now());
                    if !schedule.stops.is_empty() {
                        drop(control);
                        schedule.flush(&*backend);
                        control = lock(&thread.control);
                        continue;
                    }
                }
                let wait = schedule.next_due().map(|due| due.saturating_duration_since(Instant::now()));
                control = match wait {
                    Some(left) if left.is_zero() => break,
                    Some(left) => thread.wake.wait_timeout(control, left).unwrap_or_else(|e| e.into_inner()).0,
                    None => thread.wake.wait(control).unwrap_or_else(|e| e.into_inner()),
                };
            }
            drop(control);
            schedule.step(&Instant::now, &*backend, &mut send);
        }
    });
    if let Err(e) = spawned {
        sim_core::serve_log::warn("sim_mcp", &format!("simee mcp: cannot start a watcher thread: {e}"));
    }
    Watcher { shared }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::mpsc::{Receiver, channel};

    use super::*;
    use crate::backend::fake::Fake;

    const MS: Duration = Duration::from_millis(1);
    const SCREEN: &str = "simee://devices/phone/screen";
    const LOGS: &str = "simee://devices/phone/logs";
    const NETWORK: &str = "simee://devices/phone/network";
    const PROCESSES: &str = "simee://devices/phone/processes";

    /// A schedule on a clock the test moves, so seconds pass in no time.
    struct Stepped {
        schedule: Schedule,
        start: Instant,
        at: Cell<Duration>,
        sent: Vec<(Duration, String, Value)>,
    }

    impl Stepped {
        fn new(pace: Pace, spec: Spec) -> Stepped {
            Stepped::with_holds(pace, spec, Arc::default())
        }

        fn with_holds(pace: Pace, spec: Spec, holds: Arc<Holds>) -> Stepped {
            let start = Instant::now();
            let mut schedule = Schedule::with_holds(pace, holds);
            schedule.set(&spec, start);
            Stepped { schedule, start, at: Cell::new(Duration::ZERO), sent: Vec::new() }
        }

        /// Runs the clock to `until` ms in 10 ms strides, stepping at each.
        fn run(&mut self, backend: &Fake, until: u64, mut each: impl FnMut(u64)) {
            let mut t = self.at.get().as_millis() as u64;
            while t <= until {
                self.at.set(Duration::from_millis(t));
                each(t);
                let (start, at) = (self.start, &self.at);
                let clock = move || start + at.get();
                let mut got = Vec::new();
                self.schedule.step(&clock, backend, &mut |m, p| got.push((m.to_owned(), p)));
                self.sent.extend(got.into_iter().map(|(m, p)| (at.get(), m, p)));
                t += 10;
            }
        }

        fn updates(&self, uri: &str) -> Vec<u64> {
            self.sent
                .iter()
                .filter(|(_, m, p)| m == "notifications/resources/updated" && p["uri"] == uri)
                .map(|(at, ..)| at.as_millis() as u64)
                .collect()
        }
    }

    fn spec(uris: &[&str], list_changed: bool) -> Spec {
        Spec { uris: uris.iter().map(|u| (*u).to_owned()).collect(), list_changed }
    }

    #[test]
    fn a_screen_that_changes_every_10_ms_is_announced_once_a_second_by_default() {
        let fake = Fake::with_devices();
        fake.answer("screenshot", Ok(json!({"hash": "0"})));
        let mut run = Stepped::new(Pace::default(), spec(&[SCREEN], false));
        run.run(&fake, 3000, |t| fake.answer("screenshot", Ok(json!({"hash": t.to_string()}))));
        // Read at 0 (the baseline), then every second: 3 announcements in 3 s, 4 reads in all.
        assert_eq!(run.updates(SCREEN), [1000, 2000, 3000]);
        assert_eq!(fake.called("screenshot").len(), 4);
    }

    #[test]
    fn the_screen_rate_is_configurable_and_a_still_screen_says_nothing() {
        let fake = Fake::with_devices();
        fake.answer("screenshot", Ok(json!({"hash": "same"})));
        let pace = Pace::with_screen_fps("10").expect("fps");
        assert_eq!(pace.screen, 100 * MS);
        let mut run = Stepped::new(pace, spec(&[SCREEN], false));
        run.run(&fake, 1000, |_| {});
        assert_eq!(run.sent.len(), 0);
        assert_eq!(fake.called("screenshot").len(), 11, "read ten times a second");
        // Then it changes once: one announcement, at the next read.
        fake.answer("screenshot", Ok(json!({"hash": "new"})));
        run.run(&fake, 1200, |_| {});
        assert_eq!(run.updates(SCREEN), [1100]);
    }

    #[test]
    fn logs_that_arrive_in_a_burst_are_one_notification_with_the_state_at_the_read() {
        let fake = Fake::with_devices();
        fake.answer("logs", Ok(json!(["first"])));
        let mut run = Stepped::new(Pace::default(), spec(&[LOGS], false));
        // Thirty lines in the second after the baseline, none after.
        run.run(&fake, 3000, |t| {
            if t > 0 && t <= 300 && t % 10 == 0 {
                let lines: Vec<String> = (0..t / 10).map(|n| format!("line {n}")).collect();
                fake.answer("logs", Ok(json!(lines)));
            }
        });
        assert_eq!(run.updates(LOGS), [1000]);
        assert_eq!(fake.called("logs").len(), 4, "once a second");
    }

    #[test]
    fn requests_that_arrive_in_a_burst_are_one_notification_each_second() {
        let fake = Fake::with_devices();
        fake.answer("network_flows", Ok(json!([{"seq": 1}])));
        let mut run = Stepped::new(Pace::default(), spec(&[NETWORK], false));
        // Five requests in the second after the baseline, none after.
        run.run(&fake, 3000, |t| {
            if t > 0 && t <= 500 && t % 100 == 0 {
                let flows: Vec<Value> = (1..=1 + t / 100).map(|n| json!({"seq": n})).collect();
                fake.answer("network_flows", Ok(json!(flows)));
            }
        });
        assert_eq!(run.updates(NETWORK), [1000]);
        assert_eq!(fake.called("network_flows").len(), 4, "once a second");
    }

    #[test]
    fn inspection_turning_on_or_off_is_no_notification_and_a_tick_asks_only_for_newer_flows() {
        let fake = Fake::with_devices();
        fake.answer("network_flows", Err("no shaping proxy for this device".into()));
        let mut run = Stepped::new(Pace::default(), spec(&[NETWORK], false));
        run.run(&fake, 6000, |t| match t {
            // On with two flows already logged, off again, then on with one more than before.
            1500 => fake.answer("network_flows", Ok(json!([{"seq": 1}, {"seq": 2}]))),
            2500 => fake.answer("network_flows", Err("no shaping proxy for this device".into())),
            3500 => fake.answer("network_flows", Ok(json!([{"seq": 1}, {"seq": 2}, {"seq": 3}]))),
            // A flow logged while it is watched is announced.
            4500 => fake.answer("network_flows", Ok(json!([{"seq": 4}]))),
            _ => {}
        });
        assert_eq!(run.updates(NETWORK), [5000]);
        // The first read of a feed takes the whole log; a read after it asks past the last `seq` seen.
        let calls = fake.called("network_flows");
        assert!(calls[0].get("since").is_none(), "{calls:?}");
        assert_eq!(calls.last().expect("a read")["since"], 4);
    }

    #[test]
    fn a_proxy_restart_is_announced_once_with_a_reset_and_an_aged_out_cursor_is_not() {
        let fake = Fake::with_devices();
        fake.answer("network_flows", Ok(json!([{"seq": 5, "proxy_id": 7}])));
        let mut run = Stepped::new(Pace::default(), spec(&[NETWORK], false));
        run.run(&fake, 1000, |_| {});
        // The proxy restarted and has logged 9 flows: numbers past the cursor, but from another proxy instance.
        fake.answer("network_flows", Ok(json!([{"seq": 1, "proxy_id": 8}, {"seq": 9, "proxy_id": 8}])));
        fake.answer_with_param("network_flows", "seq", Ok(json!([{"seq": 5, "proxy_id": 8}])));
        run.run(&fake, 2000, |_| {});
        let resets = |run: &Stepped| {
            run.sent.iter().filter(|(_, m, p)| m == "notifications/resources/updated" && p["_meta"]["simee/reset"] == true).count()
        };
        assert_eq!(resets(&run), 1, "{:?}", run.sent);
        // Heavy traffic: the cursor's flow 9 aged out of a log now holding 40 and 60.
        fake.answer("network_flows", Ok(json!([{"seq": 40, "proxy_id": 8}, {"seq": 60, "proxy_id": 8}])));
        fake.answer_with_param("network_flows", "seq", Ok(json!([])));
        run.run(&fake, 3000, |_| {});
        assert_eq!(run.updates(NETWORK), [2000, 3000], "still announced as new requests");
        assert_eq!(resets(&run), 1, "but not as a reset");
    }

    const PREFS: &str = "simee://devices/phone/prefs/com.example.app/settings";

    fn prefs_resets(run: &Stepped) -> usize {
        run.sent.iter().filter(|(_, m, p)| m == "notifications/resources/updated" && p["_meta"]["simee/reset"] == true).count()
    }

    const DB: &str = "simee://devices/phone/db/com.a/n.db?sql=SELECT%20count%28%2A%29%20FROM%20t";

    #[test]
    fn a_database_query_is_polled_by_its_token_and_announced_when_its_rows_change() {
        let fake = Fake::with_devices();
        let rows =
            |n: u32, token: &str| Ok(json!({"columns": ["count(*)"], "rows": [[n]], "row_count": 1, "truncated": false, "token": token}));
        fake.answer("db_query", rows(3, "v1-a"));
        fake.answer_with_param("db_query", "if_changed", Ok(json!({"unchanged": true, "token": "v1-a"})));
        let mut run = Stepped::new(Pace::default(), spec(&[DB], false));
        run.run(&fake, 5000, |t| match t {
            // The app inserts a row at 1.5 s: the next poll's stamp moved, so it queries.
            1500 => fake.answer_with_param("db_query", "if_changed", rows(4, "v1-b")),
            // It commits to another table at 2.5 s: a new token, the same count, nothing said.
            2500 => fake.answer_with_param("db_query", "if_changed", rows(4, "v1-c")),
            3500 => fake.answer_with_param("db_query", "if_changed", Ok(json!({"unchanged": true, "token": "v1-c"}))),
            _ => {}
        });
        assert_eq!(run.updates(DB), [2000]);
        let polls = fake.called("db_query");
        // A baseline read, then a poll a second, each with the token the last read answered.
        assert_eq!(polls.len(), 6, "{polls:?}");
        assert!(polls[0].get("if_changed").is_none());
        let tokens: Vec<&Value> = polls[1..].iter().map(|p| &p["if_changed"]).collect();
        assert_eq!(tokens, [&json!("v1-a"), &json!("v1-a"), &json!("v1-b"), &json!("v1-c"), &json!("v1-c")]);
        assert!(polls.iter().all(|p| p["sql"] == "SELECT count(*) FROM t" && p[sim_api::PASSIVE] == true), "{polls:?}");
    }

    #[test]
    fn a_database_that_cant_be_read_drops_its_token_and_its_return_is_announced() {
        let fake = Fake::with_devices();
        fake.answer("db_query", Ok(json!({"columns": ["n"], "rows": [[1]], "row_count": 1, "truncated": false, "token": "v1-a"})));
        fake.answer_with_param("db_query", "if_changed", Ok(json!({"unchanged": true, "token": "v1-a"})));
        let mut run = Stepped::new(Pace::default(), spec(&[DB], false));
        run.run(&fake, 3000, |t| match t {
            // The device stops at 0.5 s and is back at 1.5 s.
            500 => {
                fake.answer("db_query", Err("device isn't running".into()));
                fake.answer_with_param("db_query", "if_changed", Err("device isn't running".into()));
            }
            1500 => {
                fake.answer("db_query", Ok(json!({"columns": ["n"], "rows": [[1]], "row_count": 1, "truncated": false, "token": "v1-a"})));
                fake.answer_with_param("db_query", "if_changed", Ok(json!({"unchanged": true, "token": "v1-a"})));
            }
            _ => {}
        });
        // Unreadable is a state (announced at 1 s), and its end too (2 s), read without a token.
        assert_eq!(run.updates(DB), [1000, 2000]);
        let polls = fake.called("db_query");
        assert!(polls[2].get("if_changed").is_none(), "{polls:?}");
        assert_eq!(polls[3]["if_changed"], "v1-a");
    }

    #[test]
    fn a_prefs_store_is_watched_through_its_feed_and_read_once() {
        let fake = Fake::with_devices();
        fake.answer("prefs_read", Ok(json!({"values": {"theme": {"type": "string", "value": "light"}}})));
        fake.answer("prefs_watch", Ok(json!({"cursor": "1:0", "events": []})));
        fake.answer_with_param("prefs_watch", "cursor", Ok(json!({"cursor": "1:0", "events": []})));
        let mut run = Stepped::new(Pace::default(), spec(&[PREFS], false));
        run.run(&fake, 3000, |t| {
            // The app writes a key at 1.5 s; the next poll has it, the one after has nothing new.
            let answer = match t {
                1500 => json!({"cursor": "1:1", "events": [{"store": "settings", "key": "theme", "old": null, "new": null}]}),
                2500 => json!({"cursor": "1:1", "events": []}),
                _ => return,
            };
            fake.answer_with_param("prefs_watch", "cursor", Ok(answer));
        });
        assert_eq!(run.updates(PREFS), [2000]);
        assert_eq!(prefs_resets(&run), 0);
        // The store is read once, as the baseline; after that only the feed is polled, once a second.
        assert_eq!(fake.called("prefs_read").len(), 1);
        let polls = fake.called("prefs_watch");
        assert_eq!(polls.len(), 4, "{polls:?}");
        assert!(polls[0].get("cursor").is_none());
        assert_eq!((polls[0]["store"].clone(), polls[0]["bundle_id"].clone()), (json!("settings"), json!("com.example.app")));
        assert!(polls.iter().all(|p| p["wait_ms"] == 0 && p[sim_api::PASSIVE] == true), "{polls:?}");
        assert_eq!((polls[1]["cursor"].clone(), polls[3]["cursor"].clone()), (json!("1:0"), json!("1:1")));
    }

    const SDK: &str = "simee://devices/phone/sdk-events/com.example.app";

    fn sdk_page(cursor: &str, events: usize, dropped: u64) -> Value {
        json!({"cursor": cursor, "events": vec![json!({"kind": "hang"}); events], "dropped": dropped, "connected": true})
    }

    #[test]
    fn an_sdk_log_past_its_first_page_is_followed_by_cursor_and_announces() {
        let fake = Fake::with_devices();
        // The baseline read is a full first page of a log that goes on: the cursor, not the page, is what is followed.
        fake.answer("sdk_events", Ok(sdk_page("g~com.example.app=1000", 1000, 0)));
        fake.answer_with_param("sdk_events", "cursor", Ok(sdk_page("g~com.example.app=1000", 0, 0)));
        let mut run = Stepped::new(Pace::default(), spec(&[SDK], false));
        run.run(&fake, 4000, |t| match t {
            1500 => fake.answer_with_param("sdk_events", "cursor", Ok(sdk_page("g~com.example.app=1003", 3, 0))),
            2500 => fake.answer_with_param("sdk_events", "cursor", Ok(sdk_page("g~com.example.app=1003", 0, 0))),
            _ => {}
        });
        assert_eq!(run.updates(SDK), [2000]);
        assert_eq!(prefs_resets(&run), 0);
        let polls = fake.called("sdk_events");
        assert!(polls[0].get("cursor").is_none());
        assert_eq!(polls[1]["cursor"], "g~com.example.app=1000");
        assert_eq!(polls[3]["cursor"], "g~com.example.app=1003");
        assert!(polls.iter().all(|p| p["wait_ms"] == 0 && p[sim_api::PASSIVE] == true), "{polls:?}");
    }

    #[test]
    fn failures_and_samples_are_followed_by_cursor_through_a_device_that_was_away() {
        const FAILURES: &str = "simee://devices/phone/failures";
        const PERF: &str = "simee://devices/phone/perf";
        let page = |list: &str, cursor: &str, n: usize| Ok(json!({"cursor": cursor, list: vec![json!({}); n]}));
        let fake = Fake::with_devices();
        for (method, list) in [("failures_watch", "failures"), ("perf_watch", "samples")] {
            fake.answer(method, page(list, "c0", 0));
            fake.answer_with_param(method, "cursor", page(list, "c0", 0));
        }
        let mut run = Stepped::new(Pace::uniform(Duration::from_secs(1)), spec(&[FAILURES, PERF], false));
        run.run(&fake, 5000, |t| match t {
            // The device restarts: its failures can't be read, and the cursor is kept.
            500 => fake.answer_with_param("failures_watch", "cursor", Err("phone isn't running".into())),
            1500 => fake.answer_with_param("perf_watch", "cursor", page("samples", "c1", 1)),
            2500 => {
                fake.answer_with_param("perf_watch", "cursor", page("samples", "c1", 0));
                fake.answer_with_param("failures_watch", "cursor", page("failures", "c1", 1));
            }
            3500 => fake.answer_with_param("failures_watch", "cursor", page("failures", "c1", 0)),
            _ => {}
        });
        assert_eq!((run.updates(FAILURES), run.updates(PERF)), (vec![3000], vec![2000]));
        let polls = fake.called("failures_watch");
        let cursors: Vec<&Value> = polls.iter().map(|p| &p["cursor"]).collect();
        assert_eq!(cursors[..5], [&Value::Null, &json!("c0"), &json!("c0"), &json!("c0"), &json!("c1")]);
        assert!(polls.iter().all(|p| p["wait_ms"] == 0 && p[sim_api::PASSIVE] == true), "{polls:?}");
    }

    #[test]
    fn an_sdk_log_that_overflowed_or_restarted_says_reset() {
        let fake = Fake::with_devices();
        fake.answer("sdk_events", Ok(sdk_page("g~com.example.app=5", 5, 0)));
        fake.answer_with_param("sdk_events", "cursor", Ok(sdk_page("g~com.example.app=5", 0, 0)));
        let mut run = Stepped::new(Pace::default(), spec(&[SDK], false));
        run.run(&fake, 4000, |t| match t {
            // Events were evicted before the cursor got to them.
            1500 => fake.answer_with_param("sdk_events", "cursor", Ok(sdk_page("g~com.example.app=20000", 1000, 9000))),
            // The host restarted: its old cursor is refused, and the log is read anew.
            2500 => fake.answer_with_param("sdk_events", "cursor", Err("the cursor is from an older log (generation g, now h)".into())),
            3500 => fake.answer_with_param("sdk_events", "cursor", Ok(sdk_page("g~com.example.app=5", 0, 0))),
            _ => {}
        });
        assert_eq!(run.updates(SDK), [2000, 3000]);
        assert_eq!(prefs_resets(&run), 2);
    }

    #[test]
    fn a_prefs_feed_that_dropped_or_restarted_says_reset() {
        let fake = Fake::with_devices();
        fake.answer("prefs_read", Ok(json!({"values": {}})));
        fake.answer("prefs_watch", Ok(json!({"cursor": "1:0", "events": []})));
        fake.answer_with_param("prefs_watch", "cursor", Ok(json!({"cursor": "1:0", "events": []})));
        let mut run = Stepped::new(Pace::default(), spec(&[PREFS], false));
        run.run(&fake, 4000, |t| {
            let answer = match t {
                1500 => json!({"cursor": "1:9", "events": [{"key": "a"}], "missed": 3}),
                2500 => json!({"cursor": "2:0", "events": [], "reset": true}),
                3500 => json!({"cursor": "2:0", "events": []}),
                _ => return,
            };
            fake.answer_with_param("prefs_watch", "cursor", Ok(answer));
        });
        assert_eq!(run.updates(PREFS), [2000, 3000]);
        assert_eq!(prefs_resets(&run), 2);
    }

    #[test]
    fn a_re_read_after_the_feed_told_of_a_change_is_a_fresh_baseline() {
        let fake = Fake::with_devices();
        let theme = |v: &str| Ok(json!({"values": {"theme": {"type": "string", "value": v}}}));
        fake.answer("prefs_read", theme("light"));
        fake.answer("prefs_watch", Ok(json!({"cursor": "1:0", "events": []})));
        fake.answer_with_param("prefs_watch", "cursor", Ok(json!({"cursor": "1:0", "events": []})));
        let mut run = Stepped::new(Pace::default(), spec(&[PREFS], false));
        run.run(&fake, 3500, |t| match t {
            // light -> dark comes through the feed, announced at 2 s.
            1500 => {
                fake.answer("prefs_read", theme("dark"));
                fake.answer_with_param("prefs_watch", "cursor", Ok(json!({"cursor": "1:1", "events": [{"key": "theme"}]})));
            }
            // The next poll fails, and dark -> light happens before the re-read: the read equals
            // the first baseline, but the client holds "dark", so it is announced, as a reset.
            2500 => {
                fake.answer("prefs_read", theme("light"));
                fake.answer_with_param("prefs_watch", "cursor", Err("the feed is gone".into()));
            }
            3100 => fake.answer_with_param("prefs_watch", "cursor", Ok(json!({"cursor": "1:0", "events": []}))),
            _ => {}
        });
        assert_eq!(run.updates(PREFS), [2000, 3000]);
        assert_eq!(prefs_resets(&run), 1);
        assert_eq!(fake.called("prefs_read").len(), 2);
    }

    fn stops(fake: &Fake) -> Vec<Value> {
        fake.called("prefs_watch").into_iter().filter(|p| p["stop"] == true).collect()
    }

    #[test]
    fn the_last_subscription_to_a_store_stops_its_feed() {
        let fake = Fake::with_devices();
        fake.answer("prefs_read", Ok(json!({"values": {}})));
        fake.answer("prefs_watch", Ok(json!({"cursor": "1:0", "events": []})));
        fake.answer_with_param("prefs_watch", "cursor", Ok(json!({"cursor": "1:0", "events": []})));
        let holds: Arc<Holds> = Arc::default();
        let mut one = Stepped::with_holds(Pace::default(), spec(&[PREFS], false), holds.clone());
        let mut two = Stepped::with_holds(Pace::default(), spec(&[PREFS, SCREEN], false), holds.clone());
        fake.answer("screenshot", Ok(json!({"hash": "AAAA"})));
        one.run(&fake, 1000, |_| {});
        two.run(&fake, 1000, |_| {});
        // One of two subscribers goes: the feed is shared, so it keeps running.
        one.schedule.set(&Spec::default(), one.start + 1005 * MS);
        one.run(&fake, 1100, |_| {});
        assert!(stops(&fake).is_empty());
        // The last goes (the other resource stays watched): its feed is stopped by its cursor, once.
        two.schedule.set(&spec(&[SCREEN], false), two.start + 1005 * MS);
        two.run(&fake, 2000, |_| {});
        let stopped = stops(&fake);
        assert_eq!(stopped.len(), 1, "{stopped:?}");
        assert_eq!((stopped[0]["cursor"].clone(), stopped[0]["store"].clone()), (json!("1:0"), json!("settings")));
        assert_eq!((stopped[0]["bundle_id"].clone(), stopped[0][sim_api::PASSIVE].clone()), (json!("com.example.app"), json!(true)));
        // Subscribing and unsubscribing 100 stores leaves no feed running: each is stopped.
        for n in 0..100u64 {
            let uri = format!("simee://devices/phone/prefs/com.example.app/store{n}");
            one.schedule.set(&spec(&[&uri], false), one.start + Duration::from_millis(2000 + n * 20));
            one.run(&fake, 2000 + n * 20 + 10, |_| {});
        }
        one.schedule.set(&Spec::default(), one.start + 4100 * MS);
        one.run(&fake, 4100, |_| {});
        assert_eq!(stops(&fake).len(), 101);
    }

    /// A fake API whose one feed (`7`) answers every spelling of the store, as the API keys a feed
    /// by the resolved device.
    fn one_feed() -> Fake {
        let fake = Fake::with_devices();
        fake.answer("prefs_read", Ok(json!({"values": {}})));
        fake.answer("prefs_watch", Ok(json!({"cursor": "7:0", "events": []})));
        fake.answer_with_param("prefs_watch", "cursor", Ok(json!({"cursor": "7:0", "events": []})));
        fake
    }

    const PREFS_BOOTED: &str = "simee://devices/booted/prefs/com.example.app/settings";

    #[test]
    fn subscriptions_naming_the_device_differently_share_the_feeds_hold() {
        let fake = one_feed();
        let holds: Arc<Holds> = Arc::default();
        let mut booted = Stepped::with_holds(Pace::default(), spec(&[PREFS_BOOTED], false), holds.clone());
        let mut udid = Stepped::with_holds(Pace::default(), spec(&[PREFS], false), holds.clone());
        booted.run(&fake, 1000, |_| {});
        udid.run(&fake, 1000, |_| {});
        // `booted` goes, but the UDID's subscription polls the same feed: it keeps running.
        booted.schedule.set(&Spec::default(), booted.start + 1005 * MS);
        booted.run(&fake, 2000, |_| {});
        udid.run(&fake, 2000, |_| {});
        assert!(stops(&fake).is_empty());
        assert_eq!(prefs_resets(&udid), 0);
        // The UDID's goes too: the feed stops, once.
        udid.schedule.set(&Spec::default(), udid.start + 2005 * MS);
        udid.run(&fake, 2100, |_| {});
        let stopped = stops(&fake);
        assert_eq!(stopped.len(), 1, "{stopped:?}");
        assert_eq!((stopped[0]["cursor"].clone(), stopped[0]["device"].clone()), (json!("7:0"), json!("phone")));
    }

    #[test]
    fn a_feed_taken_up_between_its_release_and_the_flush_keeps_running() {
        let fake = one_feed();
        let holds: Arc<Holds> = Arc::default();
        let mut one = Stepped::with_holds(Pace::default(), spec(&[PREFS], false), holds.clone());
        one.run(&fake, 1000, |_| {});
        // The last subscription goes, its stop waiting for the next flush...
        one.schedule.set(&Spec::default(), one.start + 1005 * MS);
        // ...and another connection subscribes, by another spelling, and reads the feed first.
        let mut two = Stepped::with_holds(Pace::default(), spec(&[PREFS_BOOTED], false), holds.clone());
        two.run(&fake, 0, |_| {});
        one.run(&fake, 1100, |_| {});
        assert!(stops(&fake).is_empty());
        two.run(&fake, 2000, |_| {});
        assert_eq!(prefs_resets(&two), 0);
        // Dropping a schedule lets its holds go without stopping (nothing flushes it).
        drop(two);
        assert!(!holds.held(7));
    }

    #[test]
    fn a_dropped_watcher_stops_the_feeds_only_it_followed() {
        let fake = Arc::new(Fake::with_devices());
        fake.answer("prefs_read", Ok(json!({"values": {}})));
        fake.answer("prefs_watch", Ok(json!({"cursor": "7:0", "events": []})));
        fake.answer_with_param("prefs_watch", "cursor", Ok(json!({"cursor": "7:0", "events": []})));
        let uri = "simee://devices/phone/prefs/com.example.dropped";
        let (emit, _rx) = collecting();
        let watcher = spawn(fake.clone(), spec(&[uri], false), Pace::default(), emit);
        until_called(&fake, "prefs_read");
        drop(watcher);
        let deadline = Instant::now() + WAIT;
        while stops(&fake).is_empty() {
            assert!(Instant::now() < deadline, "no stop in {WAIT:?}: {:?}", fake.called("prefs_watch"));
            std::thread::sleep(10 * MS);
        }
        assert_eq!(stops(&fake)[0]["cursor"], "7:0");
        assert!(stops(&fake)[0].get("store").is_none());
    }

    #[test]
    fn a_prefs_feed_that_ends_starts_again_and_the_store_is_read_for_the_gap() {
        let fake = Fake::with_devices();
        fake.answer("prefs_read", Ok(json!({"values": {"n": {"type": "int", "value": 1}}})));
        fake.answer("prefs_watch", Ok(json!({"cursor": "1:0", "events": []})));
        fake.answer_with_param("prefs_watch", "cursor", Ok(json!({"cursor": "1:0", "events": [], "ended": true})));
        let mut run = Stepped::new(Pace::default(), spec(&[PREFS], false));
        // The feed ends at the first poll (the device stopped); a key changed meanwhile.
        run.run(&fake, 1000, |t| {
            if t == 500 {
                fake.answer("prefs_read", Ok(json!({"values": {"n": {"type": "int", "value": 2}}})));
            }
        });
        assert!(run.updates(PREFS).is_empty());
        // The next read, at the slow pace, starts a new feed and re-reads: the change is announced.
        fake.answer("prefs_watch", Ok(json!({"cursor": "2:0", "events": []})));
        fake.answer_with_param("prefs_watch", "cursor", Ok(json!({"cursor": "2:0", "events": []})));
        run.run(&fake, 4000, |_| {});
        assert_eq!(run.updates(PREFS), [3000]);
        assert_eq!(fake.called("prefs_read").len(), 2);
        assert_eq!(fake.called("prefs_watch").last().expect("a poll")["cursor"], "2:0");
    }

    #[test]
    fn a_prefs_store_with_no_feed_is_re_read_at_the_slow_pace() {
        let fake = Fake::with_devices();
        fake.answer("prefs_watch", Err("app preferences (`prefs_*`) are not yet available on Android devices".into()));
        fake.answer("prefs_read", Ok(json!({"values": {"a": {"type": "bool", "value": true}}})));
        let all = "simee://devices/phone/prefs/com.example.app";
        let mut run = Stepped::new(Pace::default(), spec(&[all], false));
        run.run(&fake, 5000, |t| {
            if t == 2500 {
                fake.answer("prefs_read", Ok(json!({"values": {"a": {"type": "bool", "value": false}}})));
            }
        });
        assert_eq!(run.updates(all), [4000]);
        assert_eq!(fake.called("prefs_read").len(), 3, "read at 0, 2 s and 4 s");
        assert!(fake.called("prefs_watch").iter().all(|p| p.get("store").is_none() && p.get("cursor").is_none()));
    }

    #[test]
    fn each_kind_keeps_its_own_pace_and_a_busy_process_list_stays_quiet() {
        let fake = Fake::with_devices();
        fake.answer("processes", Ok(json!([{"pid": 1, "path": "/a", "cpu": 0.0}])));
        fake.answer("info", Ok(json!({"n": 0})));
        let pace = Pace::default();
        let mut run = Stepped::new(pace, spec(&[PROCESSES, "simee://devices/phone"], true));
        run.run(&fake, 4000, |t| {
            // CPU moves all the time; a process starts at 2.5 s; the info changes at 3.5 s.
            let extra = if t >= 2500 { json!([{"pid": 2, "path": "/b"}]) } else { json!([]) };
            let mut rows = vec![json!({"pid": 1, "path": "/a", "cpu": t as f64})];
            rows.extend(extra.as_array().cloned().unwrap_or_default());
            fake.answer("processes", Ok(json!(rows)));
            if t >= 3500 {
                fake.answer("info", Ok(json!({"n": 1})));
            }
        });
        assert_eq!(
            run.updates(PROCESSES),
            [4000],
            "read at 0, 2 s and 4 s: the start at 2.5 s is seen at 4 s, and CPU moving is never announced"
        );
        assert_eq!(run.updates("simee://devices/phone"), [4000]);
        assert_eq!(fake.called("processes").len(), 3);
        assert_eq!(fake.called("devices"), vec![json!({"brief": true}); 5], "the list, once a second, with no look at each device");
        assert!(run.sent.iter().all(|(_, m, _)| m != "notifications/resources/list_changed"), "no device came or went");
    }

    #[test]
    fn a_device_that_boots_or_is_deleted_changes_the_list() {
        let fake = Fake::with_devices();
        let mut run = Stepped::new(Pace::default(), spec(&[], true));
        run.run(&fake, 2000, |_| {});
        assert!(run.sent.is_empty());
        // Boot the iPhone.
        fake.answer(
            "devices",
            Ok(json!([{"udid": "phone", "state": "Booted"}, {"udid": "0000AAAA-BBBB-CCCC-DDDD-EEEEFFFF0000", "state": "Booted"}])),
        );
        run.run(&fake, 3000, |_| {});
        assert_eq!(run.sent.len(), 1);
        assert_eq!((run.sent[0].1.as_str(), run.sent[0].0), ("notifications/resources/list_changed", 3000 * MS));
        // Delete the Android one.
        fake.answer("devices", Ok(json!([{"udid": "0000AAAA-BBBB-CCCC-DDDD-EEEEFFFF0000", "state": "Booted"}])));
        run.run(&fake, 4000, |_| {});
        assert_eq!(run.sent.len(), 2);
        // A device whose name or other fields change does not change the list.
        fake.answer("devices", Ok(json!([{"udid": "0000AAAA-BBBB-CCCC-DDDD-EEEEFFFF0000", "state": "Booted", "name": "renamed"}])));
        run.run(&fake, 6000, |_| {});
        assert_eq!(run.sent.len(), 2);
    }

    #[test]
    fn unsubscribing_stops_its_reads_and_subscribing_keeps_the_others_baselines() {
        let fake = Fake::with_devices();
        fake.answer("apps", Ok(json!(["a"])));
        fake.answer("screenshot", Ok(json!({"hash": "1"})));
        let apps = "simee://devices/phone/apps";
        let mut run = Stepped::new(Pace::uniform(100 * MS), spec(&[apps], false));
        run.run(&fake, 300, |_| {});
        // Apps changes, then a screen is added before apps is next read: apps is still announced.
        fake.answer("apps", Ok(json!(["a", "b"])));
        run.schedule.set(&spec(&[apps, SCREEN], false), run.start + 305 * MS);
        run.run(&fake, 500, |_| {});
        assert_eq!(run.updates(apps).len(), 1);
        assert!(run.updates(SCREEN).is_empty(), "a new subscription's first read is its baseline");
        // Drop apps: it is never read again.
        let reads = fake.called("apps").len();
        run.schedule.set(&spec(&[SCREEN], false), run.start + 505 * MS);
        run.run(&fake, 2000, |_| {});
        assert_eq!(fake.called("apps").len(), reads);
        // Nothing watched: nothing due, so a thread would sleep for good.
        run.schedule.set(&Spec::default(), run.start + 2005 * MS);
        assert_eq!(run.schedule.next_due(), None);
    }

    #[test]
    fn two_spellings_of_a_resource_are_one_read_a_period_and_each_is_announced() {
        let (a, b) = ("simee://device/phone/screen", "simee://devices/phone/screen");
        let fake = Fake::with_devices();
        fake.answer("screenshot", Ok(json!({"hash": "0"})));
        let mut run = Stepped::new(Pace::default(), spec(&[a, b], false));
        run.run(&fake, 3000, |t| {
            if t == 1500 {
                fake.answer("screenshot", Ok(json!({"hash": "changed"})));
            }
        });
        // Reads at 0, 1 s, 2 s and 3 s: one for the pair each time.
        assert_eq!(fake.called("screenshot").len(), 4);
        // The change at 1.5 s is seen by the read at 2 s and said under each spelling, once.
        assert_eq!(run.updates(a), [2000]);
        assert_eq!(run.updates(b), [2000]);
        // A schedule of one spelling reads exactly as often.
        let single = Fake::with_devices();
        single.answer("screenshot", Ok(json!({"png": "0"})));
        Stepped::new(Pace::default(), spec(&[b], false)).run(&single, 3000, |_| {});
        assert_eq!(single.called("screenshot").len(), 4);
    }

    #[test]
    fn the_screen_pace_comes_from_the_environment_setting() {
        assert_eq!(Pace::default().screen, 1000 * MS);
        assert_eq!(Pace::with_screen_fps("2").expect("2").screen, 500 * MS);
        assert_eq!(Pace::with_screen_fps(" 0.5 ").expect("half").screen, 2000 * MS);
        assert_eq!(Pace::with_screen_fps("30").expect("max").screen.as_micros(), 33_333);
        for bad in ["0", "-1", "31", "fast", "", "NaN"] {
            let err = Pace::with_screen_fps(bad).expect_err(bad);
            assert!(err.contains(SCREEN_FPS_ENV), "{err}");
        }
        // The other kinds keep their own pace.
        let fast = Pace::with_screen_fps("10").expect("10");
        assert_eq!((fast.logs, fast.state, fast.slow), (Pace::default().logs, Pace::default().state, Pace::default().slow));
    }

    // ---- The thread ----

    fn collecting() -> (Emit, Receiver<(String, Value)>) {
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        (Arc::new(move |method, params| drop(lock(&tx).send((method.to_owned(), params)))), rx)
    }

    const TICK: Duration = Duration::from_millis(20);
    const WAIT: Duration = Duration::from_secs(5);
    const QUIET: Duration = Duration::from_millis(150);

    /// Waits for the first `method` call, failing after `WAIT` instead of spinning forever.
    fn until_called(fake: &Fake, method: &str) {
        let deadline = Instant::now() + WAIT;
        while fake.called(method).is_empty() {
            assert!(Instant::now() < deadline, "no {method} call within {WAIT:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Waits until `method`'s call count holds still for `QUIET`, and returns it; fails after
    /// `WAIT` if the calls never stop.
    fn until_quiet(fake: &Fake, method: &str) -> usize {
        let deadline = Instant::now() + WAIT;
        let mut seen = fake.called(method).len();
        loop {
            assert!(Instant::now() < deadline, "{method} calls kept coming for {WAIT:?}: {seen}");
            std::thread::sleep(QUIET);
            let now = fake.called(method).len();
            if now == seen {
                return seen;
            }
            seen = now;
        }
    }

    #[test]
    fn a_changed_resource_is_announced_and_an_unchanged_one_is_not() {
        let fake = Arc::new(Fake::with_devices());
        fake.answer("info", Ok(json!({"state": "Shutdown"})));
        let (emit, rx) = collecting();
        let _watcher = spawn(fake.clone(), spec(&["simee://devices/phone", "simee://runtimes"], false), Pace::uniform(TICK), emit);
        // Nothing for what was already there (the first read, of both, is the baseline).
        until_called(&fake, "runtimes");
        assert!(rx.recv_timeout(QUIET).is_err());
        // Only the resource whose answer changed is announced.
        fake.answer("info", Ok(json!({"state": "Booted"})));
        let (method, params) = rx.recv_timeout(WAIT).expect("update");
        assert_eq!((method.as_str(), params["uri"].clone()), ("notifications/resources/updated", json!("simee://devices/phone")));
        // Once per change.
        assert!(rx.recv_timeout(QUIET).is_err());
    }

    #[test]
    fn the_resource_list_changes_when_a_device_starts_or_appears() {
        let fake = Arc::new(Fake::with_devices());
        let (emit, rx) = collecting();
        let _watcher = spawn(fake.clone(), spec(&[], true), Pace::uniform(TICK), emit);
        until_called(&fake, "devices");
        assert!(rx.recv_timeout(QUIET).is_err());
        fake.answer("devices", Ok(json!([{"udid": "phone", "name": "phone", "state": "Shutdown", "platform": "android"}])));
        assert_eq!(rx.recv_timeout(WAIT).expect("list changed").0, "notifications/resources/list_changed");
    }

    #[test]
    fn updating_a_running_watcher_adds_and_removes_what_it_reads() {
        let fake = Arc::new(Fake::with_devices());
        fake.answer("apps", Ok(json!(["a"])));
        let (emit, rx) = collecting();
        let watcher = spawn(fake.clone(), spec(&["simee://runtimes"], false), Pace::uniform(TICK), emit);
        until_called(&fake, "runtimes");
        watcher.update(spec(&["simee://runtimes", "simee://devices/phone/apps"], false));
        until_called(&fake, "apps");
        fake.answer("apps", Ok(json!(["a", "b"])));
        assert_eq!(rx.recv_timeout(WAIT).expect("apps").1["uri"], "simee://devices/phone/apps");
        // Drop runtimes: once its in-flight read is over, no more.
        watcher.update(spec(&["simee://devices/phone/apps"], false));
        let seen = until_quiet(&fake, "runtimes");
        std::thread::sleep(QUIET);
        assert_eq!(fake.called("runtimes").len(), seen);
    }

    #[test]
    fn a_dropped_watcher_stops_reading() {
        let fake = Arc::new(Fake::with_devices());
        let (emit, rx) = collecting();
        let watcher = spawn(fake.clone(), spec(&[], true), Pace::uniform(TICK), emit);
        drop(watcher);
        // The thread may be mid-read when it is dropped: wait until its reads have stopped for good.
        let calls = until_quiet(&fake, "devices");
        fake.answer("devices", Ok(json!([])));
        std::thread::sleep(QUIET);
        assert_eq!(fake.called("devices").len(), calls, "no more reads");
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_watcher_between_reads_sleeps_instead_of_polling() {
        // A minute between reads: after the baseline, nothing runs. (The old watcher woke every
        // 10 ms to look at the clock, 100 times a second per subscriber.)
        let fake = Arc::new(Fake::with_devices());
        let (emit, _rx) = collecting();
        let _watcher = spawn(fake.clone(), spec(&[], true), Pace::uniform(Duration::from_secs(60)), emit);
        until_called(&fake, "devices");
        std::thread::sleep(QUIET);
        assert_eq!(fake.called("devices").len(), 1);
    }

    /// The cost of a subscription that nothing changes, as the watch thread's own wake-ups and
    /// CPU over `SECS` seconds, with a backend that answers at once (so it is the watcher's cost,
    /// not the device's): `cargo test --release -p simee-mcp idle_subscription -- --ignored --nocapture`.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "a measurement, 10 s"]
    fn idle_subscription_cost() {
        const SECS: u64 = 10;
        // The thread named `simee-mcp-watch`: its voluntary context switches (each is a sleep
        // that ended) and its user + system clock ticks (100 a second).
        fn watch_thread() -> Option<(u64, u64)> {
            for entry in std::fs::read_dir("/proc/self/task").ok()?.flatten() {
                let dir = entry.path();
                if std::fs::read_to_string(dir.join("comm")).ok()?.trim() != "simee-mcp-watch" {
                    continue;
                }
                let status = std::fs::read_to_string(dir.join("status")).ok()?;
                let switches = status.lines().find_map(|l| l.strip_prefix("voluntary_ctxt_switches:"))?.trim().parse().ok()?;
                let stat = std::fs::read_to_string(dir.join("stat")).ok()?;
                let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
                let ticks = fields.get(11)?.parse::<u64>().ok()? + fields.get(12)?.parse::<u64>().ok()?;
                return Some((switches, ticks));
            }
            None
        }
        for (what, uris, list_changed) in [
            ("one screen", vec![SCREEN.to_owned()], false),
            ("one screen and the resource list", vec![SCREEN.to_owned()], true),
            ("the resource list", vec![], true),
        ] {
            let fake = Arc::new(Fake::with_devices());
            fake.answer("screenshot", Ok(json!({"hash": "AAAA"})));
            let (emit, _rx) = collecting();
            let watcher = spawn(fake.clone(), Spec { uris, list_changed }, Pace::default(), emit);
            std::thread::sleep(Duration::from_millis(500));
            let before = watch_thread().expect("the watch thread");
            std::thread::sleep(Duration::from_secs(SECS));
            let after = watch_thread().expect("the watch thread");
            drop(watcher);
            println!(
                "{what}: {} wake-ups a second, {} ms of CPU in {SECS} s, {} reads",
                (after.0 - before.0) as f64 / SECS as f64,
                (after.1 - before.1) * 10,
                fake.called("screenshot").len() + fake.called("devices").len(),
            );
        }
    }
}
