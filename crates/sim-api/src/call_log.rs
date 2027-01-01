//! A server's log lines per API call (#4242): `simee serve` and `simee mcp` log a call's start and
//! its success at `debug` and a failed one as a warning, with `method`, `device`, `session` or
//! `lease`, and at the end `code` (the error code, #4279) and `elapsed_ms`. A process with no logger
//! of its own (the CLI, the desktop) logs none. Only those names and numbers are written: a
//! parameter's value or an error's text can hold what was typed.
//!
//! Where the log settings were chosen, [`heartbeat`] also says every [`HEARTBEAT`] that the server is
//! up, how many calls run and how long the oldest has: a supervisor's sign of a stalled server.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;
use sim_core::serve_log::{self, Level};

const TARGET: &str = "sim_api::call";
const HEARTBEAT_TARGET: &str = "sim_api::heartbeat";

/// How often a server's heartbeat line comes (documented in docs/mcp.md): three missed ones are a
/// minute and a half, and a day of them is under 3,000 lines.
const HEARTBEAT: Duration = Duration::from_secs(30);

/// Whether this process has a heartbeat, so its calls are kept in [`RUNNING`].
static BEATING: AtomicBool = AtomicBool::new(false);
static RUNNING: Mutex<Running> = Mutex::new(Running { next: 0, calls: BTreeMap::new() });

/// The outer calls under way, by a number that grows: the first is the oldest.
#[derive(Default)]
struct Running {
    next: u64,
    calls: BTreeMap<u64, Instant>,
}

impl Running {
    fn enter(&mut self, now: Instant) -> u64 {
        self.next += 1;
        self.calls.insert(self.next, now);
        self.next
    }

    /// How many run, and the oldest's age (zero with none).
    fn state(&self, now: Instant) -> (usize, Duration) {
        (self.calls.len(), self.calls.first_key_value().map_or(Duration::ZERO, |(_, t)| now.saturating_duration_since(*t)))
    }
}

/// Held for a map operation only, never while a call runs or a line is written.
fn running(calls: &Mutex<Running>) -> std::sync::MutexGuard<'_, Running> {
    calls.lock().unwrap_or_else(|e| e.into_inner())
}

/// The heartbeat's time.
trait Clock {
    fn now(&self) -> Instant;
    /// Waits `d`; false ends the heartbeat (a test's clock).
    fn sleep(&self, d: Duration) -> bool;
}

struct HostClock;

impl Clock for HostClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&self, d: Duration) -> bool {
        std::thread::sleep(d);
        true
    }
}

/// Tells `say` the state of `calls` now, then every [`HEARTBEAT`].
fn beat(clock: &impl Clock, calls: &Mutex<Running>, mut say: impl FnMut(usize, Duration)) {
    loop {
        let (n, oldest) = running(calls).state(clock.now());
        say(n, oldest);
        if !clock.sleep(HEARTBEAT) {
            return;
        }
    }
}

/// Starts the server's heartbeat line at `info`, on a thread of its own so no stuck call holds it.
/// Only where a log setting was chosen: the default text on stderr stays as quiet as it was.
pub fn heartbeat() {
    if !serve_log::chosen() || !serve_log::on(Level::Info, HEARTBEAT_TARGET) || BEATING.swap(true, Ordering::Relaxed) {
        return;
    }
    let say = |n: usize, oldest: Duration| {
        serve_log::emit(Level::Info, HEARTBEAT_TARGET, "simee: heartbeat", &[("in_flight", n.into()), ("oldest_ms", ms(oldest).into())]);
    };
    if let Err(e) = std::thread::Builder::new().name("simee-heartbeat".into()).spawn(move || beat(&HostClock, &RUNNING, say)) {
        serve_log::warn(HEARTBEAT_TARGET, &format!("simee: no heartbeat: {e}"));
    }
}

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

thread_local! {
    /// How many calls run on this thread, one inside the other.
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Whether a call's start and its success are logged too.
pub(crate) fn every_call() -> bool {
    serve_log::on(Level::Debug, TARGET)
}

/// A call under way in a process that logs calls or has a heartbeat.
pub(crate) struct Call {
    /// Not one that a method makes for its own work: its caller's line covers it.
    outer: bool,
    /// Its number in [`RUNNING`].
    running: Option<u64>,
}

impl Call {
    pub(crate) fn enter(method: &str, p: &Value) -> Option<Call> {
        let beating = BEATING.load(Ordering::Relaxed);
        if !beating && !serve_log::on(Level::Warn, TARGET) {
            return None;
        }
        let outer = DEPTH.replace(DEPTH.get() + 1) == 0;
        if outer && every_call() {
            serve_log::emit(Level::Debug, TARGET, "simee: call started", &fields(method, p, None));
        }
        Some(Call { outer, running: (outer && beating).then(|| running(&RUNNING).enter(Instant::now())) })
    }

    pub(crate) fn finish(self, method: &str, p: &Value, took: Duration, result: &Result<Value, String>) {
        let level = if result.is_ok() { Level::Debug } else { Level::Warn };
        if self.outer && serve_log::on(level, TARGET) {
            let message = if result.is_ok() { "simee: call done" } else { "simee: call failed" };
            serve_log::emit(level, TARGET, message, &fields(method, p, Some((took, result))));
        }
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        DEPTH.set(DEPTH.get() - 1);
        if let Some(n) = self.running {
            running(&RUNNING).calls.remove(&n);
        }
    }
}

/// What a call's line carries; `ended`: how long it took and how it ended.
fn fields(method: &str, p: &Value, ended: Option<(Duration, &Result<Value, String>)>) -> Vec<(&'static str, Value)> {
    let text = |key: &str| p.get(key).and_then(Value::as_str).filter(|v| !v.is_empty());
    let mut f = vec![("method", Value::from(method))];
    if let Some(device) = text("device").or_else(|| crate::lease::takes_device(method).then_some("booted")) {
        f.push(("device", device.into()));
    }
    let owner = text("owner");
    let session = owner.and_then(|o| o.strip_prefix(crate::lease::OWNER));
    if let Some(session) = session.or_else(|| text("session").filter(|_| crate::session_broker::is_method(method))) {
        f.push(("session", session.into()));
    } else if let Some(owner) = owner {
        f.push(("lease", owner.into()));
    }
    if let Some((took, result)) = ended {
        if let Err(e) = result {
            f.push(("code", sim_core::error_detail::classify(e).code.into()));
        }
        f.push(("elapsed_ms", ms(took).into()));
    }
    f
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn line(method: &str, p: Value, result: Result<Value, String>) -> Value {
        fields(method, &p, Some((Duration::from_millis(12), &result)))
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect::<serde_json::Map<_, _>>()
            .into()
    }

    #[test]
    fn a_failed_call_names_its_device_owner_and_code_and_nothing_it_was_given() {
        crate::table::register_table();
        let failed =
            line("type", json!({"device": "q38", "text": "hunter2", "owner": "session:s1"}), Err("typing hunter2 timed out".into()));
        assert_eq!(failed, json!({"method": "type", "device": "q38", "session": "s1", "code": "timeout", "elapsed_ms": 12}));
        let leased = line("tap", json!({"x": 1, "y": 1, "owner": "ci"}), Err("no device matches `booted`".into()));
        assert_eq!(leased, json!({"method": "tap", "device": "booted", "lease": "ci", "code": "device_not_found", "elapsed_ms": 12}));
    }

    #[test]
    fn a_call_that_works_has_no_code_and_one_without_a_device_names_none() {
        crate::table::register_table();
        assert_eq!(line("devices", json!({}), Ok(json!([]))), json!({"method": "devices", "elapsed_ms": 12}));
        let closed = line("session_close", json!({"session": "s2"}), Ok(json!({})));
        assert_eq!((closed["session"].as_str(), closed.get("code")), (Some("s2"), None));
    }

    #[test]
    fn a_process_with_no_logger_logs_no_calls() {
        assert!(Call::enter("tap", &json!({})).is_none() && !every_call());
    }

    #[test]
    fn a_start_line_has_no_code_time_or_parameter() {
        let f = fields("type", &json!({"device": "q38", "text": "hunter2", "owner": "ci"}), None);
        assert_eq!(f, [("method", json!("type")), ("device", json!("q38")), ("lease", json!("ci"))]);
    }

    type Step<'a> = Box<dyn FnOnce(Instant) + 'a>;

    /// A clock whose sleeps pass at once and run a step of the test each; it ends after the last.
    struct Steps<'a> {
        now: Cell<Instant>,
        steps: std::cell::RefCell<Vec<Step<'a>>>,
    }

    impl Clock for Steps<'_> {
        fn now(&self) -> Instant {
            self.now.get()
        }

        fn sleep(&self, d: Duration) -> bool {
            self.now.set(self.now.get() + d);
            let step = self.steps.borrow_mut().pop();
            step.map(|f| f(self.now.get())).is_some()
        }
    }

    #[test]
    fn a_heartbeat_comes_every_interval_with_the_calls_and_the_oldest_ones_age() {
        let calls = Mutex::new(Running::default());
        let mut steps: Vec<Step> = vec![
            // Two calls start as the first interval ends; one hangs, the other ends.
            Box::new(|now| {
                running(&calls).enter(now);
                running(&calls).enter(now);
            }),
            Box::new(|_| {
                running(&calls).calls.remove(&2);
            }),
            Box::new(|_| ()),
            Box::new(|_| {
                running(&calls).calls.remove(&1);
            }),
        ];
        steps.reverse();
        let clock = Steps { now: Cell::new(Instant::now()), steps: steps.into() };
        let mut said = Vec::new();
        beat(&clock, &calls, |n, oldest| said.push((n, oldest.as_secs())));
        assert_eq!(said, [(0, 0), (2, 0), (1, 30), (1, 60), (0, 0)]);
    }
}
