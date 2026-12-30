//! `hang_watch` (#184): one thread per watched app polls its main thread's scheduler state and, when
//! [`sim_core::hang::Detector`] calls a stall, captures the stack and keeps it as an event. What is
//! read and how the stack is captured are closures `ios.rs` gives (libproc, `sample`); the polling,
//! the events and their bookkeeping build and test on every host.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::hang::{self, Detector, Reading};

use crate::params::{opt_u64, str_param};

/// The most events a watch keeps; the oldest go first.
const KEPT: usize = 100;

/// A main thread's state as read: running, and thousandths of a core. `None` when the app has gone.
pub(crate) type Read = Box<dyn FnMut() -> Option<(bool, u32)> + Send>;
/// The stack of the stalled main thread, as text.
pub(crate) type Capture = Box<dyn FnMut() -> Result<String, String> + Send>;

/// What a watch was started with, echoed in each event.
pub(crate) struct Target {
    pub(crate) pid: i32,
    pub(crate) bundle_id: Option<String>,
    pub(crate) threshold_ms: u64,
}

#[derive(Default)]
struct Events {
    list: Vec<Value>,
    next_seq: u64,
    /// The app exited (or the watch was stopped): no more events come.
    ended: bool,
}

/// Where a watch's thread puts its events.
pub(crate) struct Sink(Arc<Mutex<Events>>);

impl Sink {
    /// Keeps `event` (an object) with the next `seq`; the oldest events past [`KEPT`] go.
    pub(crate) fn emit(&self, mut event: Value) {
        let mut ev = lock(&self.0);
        ev.next_seq += 1;
        event["seq"] = json!(ev.next_seq);
        ev.list.push(event);
        let over = ev.list.len().saturating_sub(KEPT);
        ev.list.drain(..over);
    }
}

struct Watch {
    stop: Sender<()>,
    events: Arc<Mutex<Events>>,
    target: Target,
}

/// The watches of this process, by device and app pid.
#[derive(Default)]
pub(crate) struct Watches {
    map: Mutex<HashMap<(String, i32), Watch>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn wall_ms() -> i64 {
    crate::ios_logs::wall_ms()
}

impl Watches {
    /// Starts watching `target.pid` of `device`, polling every `interval`. A watch already running
    /// for it is refused; one that ended with its app is replaced.
    pub(crate) fn start(
        &self,
        device: &str,
        target: Target,
        interval: Duration,
        mut read: Read,
        mut capture: Capture,
    ) -> Result<Value, String> {
        let (pid, bundle_id, threshold_ms) = (target.pid, target.bundle_id.clone(), target.threshold_ms);
        let begun = Instant::now();
        self.spawn(device, target, move |stopped, sink| {
            let mut detector = Detector::new(threshold_ms);
            // The wait is the stop channel's timeout, so a stop wakes the thread at once.
            while matches!(stopped.recv_timeout(interval), Err(RecvTimeoutError::Timeout)) {
                let Some((running, cpu_permille)) = read() else { break };
                let at_ms = begun.elapsed().as_millis() as u64;
                let Some(h) = detector.observe(Reading { at_ms, running, cpu_permille, presenting: None }) else { continue };
                let (stack, error) = match capture() {
                    Ok(s) => (Some(s), None),
                    Err(e) => (None, Some(e)),
                };
                sink.emit(json!({
                    "kind": "hang", "pid": pid, "bundle_id": bundle_id, "threshold_ms": threshold_ms,
                    "stalled_ms": h.stalled_ms, "at_ms": wall_ms(), "stack": stack, "error": error,
                }));
            }
        })
    }

    /// Runs a watch on its own thread: `run` gets the channel a stop wakes and the sink its events
    /// go to, and the watch ends when it returns. Refused while a watch of `target.pid` runs on
    /// `device` (one that ended is replaced); Android's `hang_watch` shares this bookkeeping.
    pub(crate) fn spawn(
        &self,
        device: &str,
        target: Target,
        run: impl FnOnce(&Receiver<()>, &Sink) + Send + 'static,
    ) -> Result<Value, String> {
        let key = (device.to_owned(), target.pid);
        let mut map = lock(&self.map);
        if let Some(w) = map.get(&key)
            && !lock(&w.events).ended
        {
            return Err(format!("pid {} is already watched (threshold_ms {}); stop it first", target.pid, w.target.threshold_ms));
        }
        let events = Arc::new(Mutex::new(Events::default()));
        let (stop, stopped) = mpsc::channel::<()>();
        let (pid, threshold_ms) = (target.pid, target.threshold_ms);
        let sink = Sink(Arc::clone(&events));
        std::thread::Builder::new()
            .name(format!("hang-watch-{pid}"))
            .spawn(move || {
                run(&stopped, &sink);
                lock(&sink.0).ended = true;
            })
            .map_err(|e| format!("can't start the watcher: {e}"))?;
        let started = json!({"watching": true, "pid": pid, "bundle_id": target.bundle_id, "threshold_ms": threshold_ms});
        map.insert(key, Watch { stop, events, target });
        Ok(started)
    }

    /// The pid of `device`'s watch that `pid` or `bundle_id` names (an app that has exited can't be
    /// looked up on the device, but its watch and its events are still here).
    pub(crate) fn resolve(&self, device: &str, pid: Option<i32>, bundle_id: Option<&str>) -> Result<i32, String> {
        let map = lock(&self.map);
        let mut found = map.iter().filter(|((d, p), w)| {
            d == device && pid.is_none_or(|x| x == *p) && bundle_id.is_none_or(|b| w.target.bundle_id.as_deref() == Some(b))
        });
        match (found.next(), found.next()) {
            _ if pid.is_none() && bundle_id.is_none() => Err("give `bundle_id` or `pid`".into()),
            (Some(((_, p), _)), None) => Ok(*p),
            (None, _) => Err("that app isn't watched; start a watch first".into()),
            _ => Err("more than one watch matches; give `pid`".into()),
        }
    }

    /// The events after `since` (a `seq`; 0 for all) of the watch on `pid`.
    pub(crate) fn status(&self, device: &str, pid: i32, since: u64) -> Result<Value, String> {
        let map = lock(&self.map);
        let w = map.get(&(device.to_owned(), pid)).ok_or_else(|| format!("pid {pid} isn't watched; start a watch first"))?;
        let ev = lock(&w.events);
        let events: Vec<&Value> = ev.list.iter().filter(|e| e["seq"].as_u64().unwrap_or(0) > since).collect();
        Ok(
            json!({"watching": !ev.ended, "pid": pid, "bundle_id": w.target.bundle_id, "threshold_ms": w.target.threshold_ms, "events": events}),
        )
    }

    /// Stops the watch on `pid` and answers its events.
    pub(crate) fn stop(&self, device: &str, pid: i32) -> Result<Value, String> {
        let status = self.status(device, pid, 0)?;
        if let Some(w) = lock(&self.map).remove(&(device.to_owned(), pid)) {
            let _ = w.stop.send(());
        }
        Ok(json!({"watching": false, "pid": pid, "bundle_id": status["bundle_id"], "events": status["events"]}))
    }
}

/// `threshold_ms` for a watch, and how often to read the thread: a second, or sooner for a short
/// threshold.
pub(crate) fn plan(threshold_ms: Option<i64>) -> Result<(u64, Duration), String> {
    let threshold = hang::threshold(threshold_ms)?;
    Ok((threshold, Duration::from_millis((threshold / 2).min(1000))))
}

/// What a `hang_watch` call does, read from its parameters alone.
#[derive(Debug, PartialEq)]
pub(crate) enum Action {
    /// Start a watch: the stall threshold, and how often the main thread is read.
    Start { threshold_ms: u64, interval: Duration },
    /// The watch's events after `since` (a seq).
    Status { since: u64 },
    /// End the watch and answer its events.
    Stop,
}

/// `hang_watch`'s `action` (`start` unless given) and the parameters that action takes. `schema.rs`
/// checks the advertised default of `action` through this.
pub(crate) fn action(p: &Value) -> Result<Action, String> {
    match str_param(p, "action").unwrap_or("start") {
        "start" => {
            let (threshold_ms, interval) = plan(p.get("threshold_ms").and_then(Value::as_i64))?;
            Ok(Action::Start { threshold_ms, interval })
        }
        "status" => Ok(Action::Status { since: opt_u64(p, "since").unwrap_or(0) }),
        "stop" => Ok(Action::Stop),
        other => Err(format!("unknown action `{other}`: start, status or stop")),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    fn target(threshold_ms: u64) -> Target {
        Target { pid: 7, bundle_id: Some("dev.app".into()), threshold_ms }
    }

    fn wait_for(w: &Watches, n: usize) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let s = w.status("d", 7, 0).expect("status");
            if s["events"].as_array().is_some_and(|e| e.len() >= n) || Instant::now() > deadline {
                return s;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_stalled_main_thread_becomes_one_event_with_its_stack() {
        let w = Watches::default();
        let captures = Arc::new(AtomicU32::new(0));
        let c = Arc::clone(&captures);
        let capture: Capture = Box::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
            Ok("main-thread: busy()".to_owned())
        });
        w.start("d", target(30), Duration::from_millis(5), Box::new(|| Some((true, 990))), capture).expect("start");
        let s = wait_for(&w, 1);
        std::thread::sleep(Duration::from_millis(60));
        let s2 = w.status("d", 7, 0).expect("status");
        assert_eq!(s2["events"].as_array().map(Vec::len), Some(1), "one event per stall: {s2}");
        let ev = &s["events"][0];
        assert_eq!((ev["kind"].as_str(), ev["seq"].as_u64(), ev["pid"].as_i64()), (Some("hang"), Some(1), Some(7)));
        assert_eq!((ev["stack"].as_str(), ev["bundle_id"].as_str()), (Some("main-thread: busy()"), Some("dev.app")));
        assert!(ev["stalled_ms"].as_u64().is_some_and(|ms| ms >= 30), "{ev}");
        assert_eq!(captures.load(Ordering::SeqCst), 1, "sampled once, at the stall");
        // `since` pages past what was read.
        assert_eq!(w.status("d", 7, 1).expect("since")["events"].as_array().map(Vec::len), Some(0));
        assert_eq!(w.stop("d", 7).expect("stop")["events"].as_array().map(Vec::len), Some(1));
        assert!(w.status("d", 7, 0).is_err(), "stopped watches are forgotten");
    }

    #[test]
    fn a_responsive_app_costs_no_capture_and_makes_no_event() {
        let w = Watches::default();
        let capture: Capture = Box::new(|| panic!("nothing stalled"));
        w.start("d", target(20), Duration::from_millis(2), Box::new(|| Some((false, 3))), capture).expect("start");
        std::thread::sleep(Duration::from_millis(100));
        let s = w.status("d", 7, 0).expect("status");
        assert_eq!((s["watching"].as_bool(), s["events"].as_array().map(Vec::len)), (Some(true), Some(0)), "{s}");
        w.stop("d", 7).expect("stop");
    }

    #[test]
    fn a_failed_capture_is_an_event_that_says_why_and_an_exited_app_ends_the_watch() {
        let w = Watches::default();
        let left = Arc::new(AtomicU32::new(40));
        let l = Arc::clone(&left);
        let read: Read = Box::new(move || (l.fetch_sub(1, Ordering::SeqCst) > 0).then_some((true, 999)));
        w.start("d", target(10), Duration::from_millis(2), read, Box::new(|| Err("sample: not permitted".into()))).expect("start");
        let s = wait_for(&w, 1);
        assert_eq!((s["events"][0]["stack"].is_null(), s["events"][0]["error"].as_str()), (true, Some("sample: not permitted")));
        let deadline = Instant::now() + Duration::from_secs(10);
        while w.status("d", 7, 0).expect("status")["watching"] == true && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(w.status("d", 7, 0).expect("status")["watching"], false);
        // An ended watch can be started again.
        w.start("d", target(10), Duration::from_millis(2), Box::new(|| None), Box::new(|| Ok(String::new()))).expect("restart");
    }

    #[test]
    fn a_watch_is_found_by_pid_or_bundle_id() {
        let w = Watches::default();
        w.start("d", target(1000), Duration::from_millis(50), Box::new(|| Some((false, 0))), Box::new(|| Ok(String::new())))
            .expect("start");
        assert_eq!(w.resolve("d", None, Some("dev.app")), Ok(7));
        assert_eq!(w.resolve("d", Some(7), None), Ok(7));
        assert!(w.resolve("d", Some(8), None).is_err());
        assert!(w.resolve("other", None, Some("dev.app")).is_err());
        assert!(w.resolve("d", None, None).is_err());
        w.stop("d", 7).expect("stop");
    }

    #[test]
    fn a_pid_is_watched_once() {
        let w = Watches::default();
        w.start("d", target(1000), Duration::from_millis(50), Box::new(|| Some((false, 0))), Box::new(|| Ok(String::new())))
            .expect("start");
        let err = w.start("d", target(500), Duration::from_millis(50), Box::new(|| Some((false, 0))), Box::new(|| Ok(String::new())));
        assert!(err.is_err_and(|e| e.contains("already watched")));
        w.stop("d", 7).expect("stop");
        assert!(w.stop("d", 7).is_err());
    }

    #[test]
    fn the_poll_interval_is_a_second_or_half_a_short_threshold() {
        assert_eq!(plan(None).expect("default"), (2000, Duration::from_secs(1)));
        assert_eq!(plan(Some(400)).expect("short"), (400, Duration::from_millis(200)));
        assert!(plan(Some(10)).is_err());
    }

    #[test]
    fn a_watch_action_is_start_unless_given_and_each_takes_its_own_parameters() {
        assert_eq!(action(&json!({})), Ok(Action::Start { threshold_ms: 2000, interval: Duration::from_secs(1) }));
        assert_eq!(
            action(&json!({"action": "start", "threshold_ms": 400})),
            Ok(Action::Start { threshold_ms: 400, interval: Duration::from_millis(200) })
        );
        assert_eq!(action(&json!({"action": "status", "since": 7})), Ok(Action::Status { since: 7 }));
        assert_eq!(action(&json!({"action": "status"})), Ok(Action::Status { since: 0 }));
        assert_eq!(action(&json!({"action": "stop"})), Ok(Action::Stop));
        assert!(action(&json!({"threshold_ms": 10})).is_err());
        assert_eq!(action(&json!({"action": "pause"})).err().as_deref(), Some("unknown action `pause`: start, status or stop"));
    }
}
