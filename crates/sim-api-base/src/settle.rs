//! The settle wait's API side: its options, result and wait loop. The rule, the tree walk and
//! [`Settler`] are pure logic in `sim_core::settle`, re-exported here for both platforms.
//!
//! An Android device's tree is the guest's own processes, read over adb (`sim_android::settle`):
//! the same [`Rule`], [`Settler`] and result (`options`, `put_load`), sampled by `wait`.

use std::time::Duration;

use serde_json::{Value, json};

pub use sim_core::settle::{
    Busy, Cpu, Entry, IOS_SAMPLE_EVERY, Load, Mark, Procs, Replay, Rule, Settler, Tree, default_concurrency, default_settle_timeout,
    replay, tree,
};

use crate::params::{opt_bool, opt_u64};

/// The settle rule from `prefix` + `cpu_pct`, `window_s` and `foreground` (the defaults where
/// absent): `settle_` for `boot` and `boot_many`, none for `settle`. The same on both platforms.
pub fn rule(p: &Value, prefix: &str) -> Result<Rule, String> {
    let mut rule = Rule::default();
    let key = |name: &str| format!("{prefix}{name}");
    match p.get(key("cpu_pct")) {
        None | Some(Value::Null) => {}
        Some(v) => {
            rule.cpu_pct =
                v.as_f64().filter(|x| *x >= 0.0).ok_or_else(|| format!("{} must be a number of % of a core, not {v}", key("cpu_pct")))?
        }
    }
    match p.get(key("window_s")) {
        None | Some(Value::Null) => {}
        Some(v) => {
            rule.window = Duration::from_secs(v.as_u64().ok_or_else(|| format!("{} must be whole seconds, not {v}", key("window_s")))?)
        }
    }
    if let Some(fg) = opt_bool(p, &key("foreground"))? {
        rule.foreground = fg;
    }
    Ok(rule)
}

/// `settle`'s rule and how long it waits (`timeout_s`, default 600 s).
pub fn options(p: &Value) -> Result<(Rule, Duration), String> {
    let rule = rule(p, "")?;
    Ok((rule, opt_u64(p, "timeout_s").map_or_else(|| default_settle_timeout(1), Duration::from_secs)))
}

/// [`options`] for an Android guest: in software mode (`software`) the CPU threshold the caller
/// didn't give is [`sim_core::settle::SOFTWARE_CPU_PCT`] (#4389).
pub fn options_for(p: &Value, software: bool) -> Result<(Rule, Duration), String> {
    let (rule, timeout) = options(p)?;
    let explicit = !matches!(p.get("cpu_pct"), None | Some(Value::Null));
    Ok((if software { rule.for_software(explicit) } else { rule }, timeout))
}

/// Why a wait that ran out of time didn't settle, naming the busiest process it saw when it knows.
pub fn not_settled(settler: &Settler, rule: Rule, timeout: Duration) -> String {
    format!("device did not settle within {}s {}", timeout.as_secs(), last_load(settler, rule))
}

/// How the error of an iOS call canceled on its way starts.
#[cfg(target_os = "macos")]
pub const CANCELED: &str = "canceled";
/// How the error of a boot starts whose cancel came before its device was up: whoever shut the device
/// down then may have come too early to stop it.
pub const CANCELED_BOOTING: &str = "canceled while it booted";
/// How the error of a settle wait starts that heard of its call's cancel: the device was up, so the shutdown of whoever let go
/// of the call stopped it, and another call may have booted it since (#6042).
pub const CANCELED_SETTLING: &str = "canceled while it settled";

/// How the error of a `boot {ready: "ui"}` canceled once its device was up starts.
pub const CANCELED_READING: &str = "canceled before its screen could be read";

/// The last window as a wait's error gives it: the judged load, and the busiest process
/// (`name (pid, N % of a core)`) when its name was read.
fn last_load(settler: &Settler, rule: Rule) -> String {
    let what = if rule.foreground { " in the foreground" } else { "" };
    let pct = settler.load().map_or_else(|| "no process tree".to_owned(), |l| format!("{:.0} % of a core{what}", l.judged_pct(&rule)));
    let mut said = format!("({pct} over the last {}s)", rule.window.as_secs());
    if let Some(Busy { pid, name: Some(name), cpu_pct }) = settler.busiest(1).pop() {
        said.push_str(&format!("; the busiest process was {name} (pid {pid}, {cpu_pct:.0} % of a core)"));
    }
    said
}

/// How many processes an unsettled result lists.
#[cfg(any(target_os = "macos", test, feature = "testing"))]
const BUSIEST: usize = 5;

/// What a wait that ran out of time adds to its result: why, and the processes that were busy
/// over the last window, busiest first (by the CPU the rule judges).
#[cfg(any(target_os = "macos", test, feature = "testing"))]
pub fn put_unsettled(result: &mut Value, settler: &Settler, rule: Rule, timeout: Duration) {
    result["settled"] = json!(false);
    result["settle_error"] = json!(not_settled(settler, rule, timeout));
    let busiest = settler.busiest(BUSIEST).into_iter();
    result["busiest"] = busiest.map(|b| json!({"name": b.name, "pid": b.pid, "cpu_pct": round(b.cpu_pct)})).collect();
}

/// A settle wait's last figures: processes, and CPU over the window (all of it, and the
/// background-QoS and foreground parts); and the CPU seconds the tree used over the whole wait
/// (from the boot when the wait followed one).
pub fn put_load(result: &mut Value, settler: &Settler) {
    let load = settler.load();
    let used = settler.used();
    result["cpu_s"] = json!(round(used.total_s));
    result["background_cpu_s"] = json!(round(used.background_s));
    result["procs"] = json!(settler.procs());
    result["cpu_pct"] = json!(load.map(|l| round(l.total_pct)));
    result["background_cpu_pct"] = json!(load.map(|l| round(l.background_pct)));
    result["foreground_cpu_pct"] = json!(load.map(|l| round(l.foreground_pct())));
}

/// To a tenth, as every timing and percentage in a result is.
pub fn round(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// How a settle wait ended: `at` seconds after it started, or `None` when it ran out of time or
/// its call was `canceled`; the settler holds the last CPU figure and process count either way.
pub struct Settled {
    pub at: Option<f64>,
    pub canceled: bool,
    pub settler: Settler,
}

impl Settled {
    /// Why the wait didn't settle: canceled, or out of time.
    pub fn error(&self, rule: Rule, timeout: Duration) -> String {
        if self.canceled {
            return format!("{CANCELED_SETTLING} {}", last_load(&self.settler, rule));
        }
        not_settled(&self.settler, rule, timeout)
    }

    /// What a boot canceled while its device settled answers: the wait's last load and the timings
    /// so far, the device up `boot_s` into the call and the call now `at_s` old.
    #[cfg(any(target_os = "macos", all(unix, any(test, feature = "testing"))))]
    pub fn canceled_after(&self, rule: Rule, boot_s: f64, at_s: f64) -> String {
        format!("{}; it had booted in {} s and settled for {} s", self.error(rule, Duration::ZERO), round(boot_s), round(at_s - boot_s))
    }
}

/// A settle wait's clock: seconds from any origin, and the pause between two samples.
pub trait Clock {
    fn now(&mut self) -> f64;
    fn pause(&mut self);
}

/// The host's clock from `start`, sampling every `every` (1 s over adb; iOS's
/// [`IOS_SAMPLE_EVERY`]).
pub struct Host {
    pub start: std::time::Instant,
    pub every: Duration,
}

impl Clock for Host {
    fn now(&mut self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    fn pause(&mut self) {
        std::thread::sleep(self.every);
    }
}

/// Whether a settle wait may answer yet: one that starts with the boot call samples while the
/// device boots (and its profile is applied), so the window fills meanwhile, and answers only
/// once the boot is done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    /// Sample, but don't answer: the boot is still running. Only iOS boots behind a gate.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Booting,
    /// Answer at the first sample whose window reads quiet; the timeout runs from here.
    Open,
    /// The boot failed: stop without an answer.
    Abandoned,
}

/// Waits until a device is settled by `settler`'s rule, for at most `timeout` after `gate`
/// opens: `sample` reads it once per [`Clock::pause`], as (seconds on its own clock, its process
/// tree), or `None` when it couldn't be read this time (a probe that failed, a device whose tree
/// doesn't exist yet; the wait goes on). `at` is the clock's own time when it settled, so a clock that started before this call (a
/// boot call's, read by a thread spawned later) counts from there. Every sample
/// counts toward the window, those taken while the gate was [`Gate::Booting`] too, so a burst
/// during the boot or just after it is still in the window when the wait may answer.
///
/// A call canceled on this thread ([`crate::progress::call_canceled`]) ends the wait before its
/// next sample; a wait on a thread of its own hears of it from its call (`Beside::finish`).
pub fn wait(
    mut settler: Settler,
    timeout: Duration,
    mut sample: impl FnMut() -> Option<(f64, Tree)>,
    clock: &mut impl Clock,
    mut gate: impl FnMut() -> Gate,
) -> Settled {
    let mut opened: Option<f64> = None;
    loop {
        let g = gate();
        let canceled = crate::progress::call_canceled();
        if g == Gate::Abandoned || canceled {
            return Settled { at: None, canceled, settler };
        }
        if g == Gate::Open && opened.is_none() {
            opened = Some(clock.now());
        }
        if let Some((t, tree)) = sample()
            && settler.push(t, tree)
            && opened.is_some()
        {
            return Settled { at: Some(clock.now()), canceled: false, settler };
        }
        if opened.is_some_and(|o| clock.now() - o >= timeout.as_secs_f64()) {
            return Settled { at: None, canceled: false, settler };
        }
        clock.pause();
    }
}

/// A settle wait on a thread of its own beside a boot (#2184): it samples from the boot call on,
/// so its window fills while the device boots and its profile is applied, and may answer once
/// [`Beside::finish`] opens its gate. Dropped before that (the boot failed), the wait is abandoned
/// and its thread ends at its next sample. Only iOS boots this way.
#[cfg(any(target_os = "macos", test, feature = "testing"))]
pub struct Beside {
    gate: std::sync::Arc<std::sync::Mutex<Gate>>,
    ended: std::sync::mpsc::Receiver<Settled>,
}

#[cfg(any(target_os = "macos", test, feature = "testing"))]
impl Beside {
    /// Starts `wait` (a [`wait`] behind the gate it is given) on its thread.
    pub fn start(wait: impl FnOnce(&mut dyn FnMut() -> Gate) -> Settled + Send + 'static) -> Beside {
        let gate = std::sync::Arc::new(std::sync::Mutex::new(Gate::Booting));
        let (tx, ended) = std::sync::mpsc::channel();
        let theirs = gate.clone();
        std::thread::spawn(move || {
            let _ = tx.send(wait(&mut || *lock(&theirs)));
        });
        Beside { gate, ended }
    }

    /// The boot is done: the wait may answer. Returns how it ended; once `canceled` says so, that
    /// is at its next sample at the latest.
    pub fn finish(self, canceled: &dyn Fn() -> bool) -> Result<Settled, String> {
        use std::sync::mpsc::RecvTimeoutError;
        *lock(&self.gate) = Gate::Open;
        loop {
            match self.ended.recv_timeout(CANCEL_LOOK) {
                Ok(settled) => return Ok(settled),
                Err(RecvTimeoutError::Disconnected) => return Err("the settle wait panicked".into()),
                Err(RecvTimeoutError::Timeout) if canceled() => {
                    *lock(&self.gate) = Gate::Abandoned;
                    let ended = self.ended.recv().map_err(|_| "the settle wait panicked".to_owned())?;
                    return Ok(Settled { at: None, canceled: true, ..ended });
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

#[cfg(any(target_os = "macos", test, feature = "testing"))]
impl Drop for Beside {
    fn drop(&mut self) {
        *lock(&self.gate) = Gate::Abandoned;
    }
}

/// How often a call waiting for its settle wait looks whether it was canceled.
#[cfg(any(target_os = "macos", test, feature = "testing"))]
const CANCEL_LOOK: Duration = Duration::from_millis(20);

#[cfg(any(target_os = "macos", test, feature = "testing"))]
fn lock(gate: &std::sync::Mutex<Gate>) -> std::sync::MutexGuard<'_, Gate> {
    gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A [`Settler`] for `rule`: [`Settler::since_boot`] for a device this call booted, and
/// [`Settler::traced`] when the caller asked for the samples (`settle_trace`).
pub fn settler(rule: Rule, since_boot: bool, traced: bool) -> Settler {
    let s = if since_boot { Settler::since_boot(rule) } else { Settler::new(rule) };
    if traced { s.traced() } else { s }
}

/// The windows a trace is replayed at besides the rule's own: the 5 s window #2184 measures and
/// a shorter one, to show how close a late burst came.
const REPLAY_WINDOWS: [u64; 3] = [3, 5, 10];

/// `settle_trace`'s result: the samples, as `[t, cpu_pct, background_cpu_pct]` over the interval
/// each one ends (the first: `[t, null, null]`), on the sampler's clock (iOS: seconds from the boot
/// call, like `settle_s`; Android `settle`: the guest's uptime, not `settle_s`'s clock), and
/// the rule replayed at `REPLAY_WINDOWS` and its own window: where each would have settled,
/// and when a whole window of that length read busy again after that (a false settle). `open_s`
/// is when the wait could first answer, on the same clock (a boot's: once the boot and its
/// profile returned; 0 for `settle`), so each replay's `settled_s` is what a wait with that
/// window would have reported.
pub fn put_trace(result: &mut Value, settler: &Settler, rule: Rule, open_s: f64) {
    let trace = settler.trace();
    let mut prev: Option<f64> = None;
    let samples: Vec<Value> = trace
        .iter()
        .map(|m| {
            let row = match prev.map(|p| m.t - p).filter(|dt| *dt > 0.0) {
                Some(dt) => json!([round(m.t), round(100.0 * m.used.total_s / dt), round(100.0 * m.used.background_s / dt)]),
                None => json!([round(m.t), null, null]),
            };
            prev = Some(m.t);
            row
        })
        .collect();
    let mut windows: Vec<u64> = REPLAY_WINDOWS.into();
    windows.push(rule.window.as_secs());
    windows.sort_unstable();
    windows.dedup();
    let replays: Vec<Value> = windows
        .into_iter()
        .map(|w| {
            let r = replay(trace, Rule { window: Duration::from_secs(w), ..rule }, open_s);
            json!({"window_s": w, "settled_s": r.settled_s.map(round), "unsettled_s": r.unsettled_s.map(round)})
        })
        .collect();
    result["trace"] = json!({"samples": samples, "open_s": round(open_s), "replay": replays});
}

/// What this module's tests and `simee-api`'s wait on.
#[cfg(any(test, feature = "testing"))]
pub mod testing {
    use super::*;

    /// The tree #6023 measured: a device's `diagnosticd` at 41 % of a core and `apsd` at 20 %,
    /// and a little of everything else, `t` seconds in.
    pub fn never_quiet(t: f64) -> Tree {
        let rows = [(100, "launchd_sim", 0.0), (110, "SpringBoard", 0.01), (120, "diagnosticd", 0.41), (121, "apsd", 0.2)];
        Tree {
            cpu: rows.iter().map(|r| (r.0, Cpu { total_s: r.2 * t, background_s: 0.0 })).collect(),
            names: rows.iter().map(|r| (r.0, r.1.to_owned())).collect(),
            springboard: true,
        }
    }

    /// A [`Beside`] over a device that never goes quiet, sampled every `every`.
    pub fn beside_busy(every: Duration, timeout: Duration) -> Beside {
        Beside::start(move |gate| {
            let start = std::time::Instant::now();
            let sample = || {
                let t = start.elapsed().as_secs_f64();
                Some((t, never_quiet(t)))
            };
            let rule = Rule { window: Duration::from_millis(100), ..Rule::default() };
            wait(Settler::since_boot(rule), timeout, sample, &mut Host { start, every }, gate)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{beside_busy, never_quiet};
    use super::*;

    /// A device's tree with SpringBoard and `cpu` s of CPU used.
    fn sample(cpu: f64) -> Tree {
        Tree { cpu: [(110, Cpu { total_s: cpu, background_s: 0.0 })].into(), springboard: true, ..Tree::default() }
    }

    /// iOS's `settle` reads these: the same defaults, keys and messages as before Android shared
    /// them (`ios.rs`'s own tests pin them on macOS too).
    #[test]
    fn software_mode_lifts_the_default_threshold_unless_one_is_given() {
        let none = json!({});
        assert_eq!(options_for(&none, false).expect("o").0.cpu_pct, 10.0);
        assert_eq!(options_for(&none, true).expect("o").0.cpu_pct, sim_core::settle::SOFTWARE_CPU_PCT);
        assert_eq!(options_for(&json!({"cpu_pct": 10}), true).expect("o").0.cpu_pct, 10.0, "explicit stands");
        assert_eq!(options_for(&json!({"cpu_pct": null}), true).expect("o").0.cpu_pct, sim_core::settle::SOFTWARE_CPU_PCT);
    }

    #[test]
    fn a_timeout_names_the_busiest_process_and_its_result_lists_them() {
        let mut clock = Ticks::default();
        let mut t = -1.0;
        let rule = Rule::default();
        let settled = wait(
            Settler::since_boot(rule),
            Duration::from_secs(30),
            || {
                t += 1.0;
                Some((t, never_quiet(t)))
            },
            &mut clock,
            || Gate::Open,
        );
        let timeout = Duration::from_secs(30);
        let e = "device did not settle within 30s (62 % of a core in the foreground over the last 10s); \
                 the busiest process was diagnosticd (pid 120, 41 % of a core)";
        assert_eq!((settled.at, settled.canceled, settled.error(rule, timeout).as_str()), (None, false, e));
        let mut r = json!({});
        put_unsettled(&mut r, &settled.settler, rule, timeout);
        assert_eq!(
            r,
            json!({"settled": false, "settle_error": e, "busiest": [
                {"name": "diagnosticd", "pid": 120, "cpu_pct": 41.0}, {"name": "apsd", "pid": 121, "cpu_pct": 20.0},
                {"name": "SpringBoard", "pid": 110, "cpu_pct": 1.0}]})
        );
    }

    #[test]
    fn a_canceled_call_ends_its_wait_before_the_next_sample() {
        let mut clock = Ticks::default();
        let samples = std::rc::Rc::new(std::cell::Cell::new(0));
        let taken = samples.clone();
        let hooks = sim_api_core::progress::CallHooks { canceled: Box::new(move || taken.get() == 3), progress: Box::new(|_| {}) };
        let rule = Rule::default();
        let settled = sim_api_core::progress::with_call_hooks(hooks, || {
            wait(
                Settler::new(rule),
                Duration::from_secs(600),
                || {
                    samples.set(samples.get() + 1);
                    let t = f64::from(samples.get());
                    Some((t, never_quiet(t)))
                },
                &mut clock,
                || Gate::Open,
            )
        });
        assert!(settled.at.is_none() && settled.canceled);
        assert_eq!((samples.get(), clock.pauses), (3, 3), "no sample after the cancel");
        let e = settled.error(rule, Duration::from_secs(600));
        assert!(e.starts_with("canceled while it settled (62 % of a core") && e.contains("diagnosticd"), "{e}");
    }

    #[test]
    fn a_wait_beside_a_boot_ends_within_a_sample_of_the_cancel_and_with_the_boot() {
        let every = Duration::from_millis(500);
        let canceled = std::time::Instant::now() + Duration::from_millis(700);
        let settled = beside_busy(every, Duration::from_secs(600)).finish(&|| std::time::Instant::now() >= canceled).expect("ended");
        assert!(settled.canceled && settled.at.is_none() && settled.settler.procs() == 4);
        // One sample interval, and slack for a loaded host: nowhere near the 600 s deadline.
        assert!(canceled.elapsed() < every + Duration::from_secs(5), "{:?}", canceled.elapsed());
        // No cancel: its own timeout.
        let late = beside_busy(Duration::from_millis(5), Duration::from_millis(50)).finish(&|| false).expect("ended");
        assert!(!late.canceled && late.at.is_none());
        // The boot failed: dropped, the wait ends too.
        let (tx, rx) = std::sync::mpsc::channel();
        drop(Beside::start(move |gate| {
            while gate() != Gate::Abandoned {
                std::thread::sleep(Duration::from_millis(1));
            }
            tx.send(()).ok();
            Settled { at: None, canceled: false, settler: Settler::new(Rule::default()) }
        }));
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Ok(()), "abandoned");
    }

    #[test]
    fn settle_options_are_unchanged_for_ios() {
        let (rule_, timeout) = options(&json!({})).expect("defaults");
        assert_eq!(rule_, Rule { cpu_pct: 10.0, window: Duration::from_secs(10), foreground: true });
        assert_eq!(timeout, Duration::from_secs(600));
        let p = json!({"cpu_pct": 7.5, "window_s": 3, "foreground": false, "timeout_s": 30});
        assert_eq!(
            options(&p).expect("given"),
            (Rule { cpu_pct: 7.5, window: Duration::from_secs(3), foreground: false }, Duration::from_secs(30))
        );
        let boot = json!({"settle_cpu_pct": 5.0, "settle_window_s": 20, "settle_foreground": false, "cpu_pct": 99.0});
        assert_eq!(rule(&boot, "settle_").expect("boot"), Rule { cpu_pct: 5.0, window: Duration::from_secs(20), foreground: false });
        assert_eq!(options(&json!({"cpu_pct": "5"})), Err("cpu_pct must be a number of % of a core, not \"5\"".into()));
        assert_eq!(options(&json!({"window_s": -1})), Err("window_s must be whole seconds, not -1".into()));
        assert!(options(&json!({"foreground": "yes"})).is_err());
        assert_eq!(options(&json!({"cpu_pct": null, "window_s": null})).expect("nulls").0, Rule::default());
    }

    #[test]
    fn a_settle_result_is_unchanged_for_ios() {
        let mut settler = Settler::new(Rule::default());
        let tree = |total_s, background_s| Tree { cpu: [(1, Cpu { total_s, background_s })].into(), springboard: true, ..Tree::default() };
        settler.push(0.0, tree(0.0, 0.0));
        settler.push(10.0, tree(3.0, 2.0));
        let mut r = json!({});
        put_load(&mut r, &settler);
        assert_eq!(
            r,
            json!({"procs": 1, "cpu_pct": 30.0, "background_cpu_pct": 20.0, "foreground_cpu_pct": 10.0, "cpu_s": 3.0, "background_cpu_s": 2.0})
        );
        assert_eq!(
            not_settled(&settler, Rule::default(), Duration::from_secs(60)),
            "device did not settle within 60s (10 % of a core in the foreground over the last 10s)"
        );
        assert_eq!(
            not_settled(&Settler::new(Rule::default()), Rule { foreground: false, ..Rule::default() }, Duration::from_secs(5)),
            "device did not settle within 5s (no process tree over the last 10s)"
        );
    }

    /// A clock that moves a second per pause, and counts them.
    #[derive(Default)]
    struct Ticks {
        t: f64,
        pauses: usize,
    }

    impl Clock for Ticks {
        fn now(&mut self) -> f64 {
            self.t
        }

        fn pause(&mut self) {
            self.t += 1.0;
            self.pauses += 1;
        }
    }

    #[test]
    fn a_wait_samples_until_settled_on_the_samples_own_clock() {
        // 50 % for the first 2 s, then 1 %; the device's clock starts at 1000 s.
        let mut cpu = 0.0;
        let mut n = 0;
        let mut clock = Ticks::default();
        let rule = Rule { cpu_pct: 10.0, window: Duration::from_secs(2), foreground: true };
        let settled = wait(
            Settler::new(rule),
            Duration::from_secs(60),
            || {
                cpu += if n < 2 { 0.5 } else { 0.01 };
                n += 1;
                Some((1000.0 + f64::from(n), sample(cpu)))
            },
            &mut clock,
            || Gate::Open,
        );
        // The fourth sample's window no longer holds the busy interval: three pauses in.
        assert_eq!((settled.at, clock.pauses), (Some(3.0), 3));
        assert!(settled.settler.cpu_pct().is_some_and(|p| (p - 1.0).abs() < 0.01), "{:?}", settled.settler.cpu_pct());
    }

    #[test]
    fn a_wait_rides_out_failed_samples_and_stops_at_its_timeout() {
        let mut clock = Ticks::default();
        let mut tries = 0;
        let busy = wait(
            Settler::new(Rule { window: Duration::from_secs(1), ..Rule::default() }),
            Duration::from_secs(5),
            || {
                tries += 1;
                // Every other probe fails; the others find a device at 100 %.
                (tries % 2 == 0).then(|| (f64::from(tries), sample(f64::from(tries))))
            },
            &mut clock,
            || Gate::Open,
        );
        assert_eq!(busy.at, None);
        assert_eq!((tries, clock.pauses), (6, 5), "a sample at 0..=5 s, then the timeout");
        assert!(busy.settler.cpu_pct().is_some_and(|p| p > 90.0));
        let mut clock = Ticks::default();
        let never = wait(Settler::new(Rule::default()), Duration::from_secs(2), || None, &mut clock, || Gate::Open);
        assert!(never.at.is_none() && never.settler.load().is_none());
    }

    /// A device that is busy (100 %) for its first 2 s, then quiet (1 %), with a burst at 400 % over
    /// `burst`; sampled each second from 0 s by a 5 s window wait whose gate opens at `open` s.
    fn gated(open: f64, burst: std::ops::Range<f64>, timeout: u64) -> (Settled, Ticks) {
        let mut clock = Ticks::default();
        let rule = Rule { cpu_pct: 10.0, window: Duration::from_secs(5), foreground: true };
        // The time of the next sample, which the gate reads too.
        let next = std::cell::Cell::new(0.0);
        let mut cpu = 0.0;
        let settled = wait(
            Settler::since_boot(rule).traced(),
            Duration::from_secs(timeout),
            || {
                let t = next.get();
                let tree = sample(cpu);
                cpu += if t < 2.0 {
                    1.0
                } else if burst.contains(&t) {
                    4.0
                } else {
                    0.01
                };
                next.set(t + 1.0);
                Some((t, tree))
            },
            &mut clock,
            || if next.get() >= open { Gate::Open } else { Gate::Booting },
        );
        (settled, clock)
    }

    #[test]
    fn a_wait_counts_from_its_clock_start_not_from_when_the_thread_began() {
        // The clock started with the boot call; the sampler thread began 4 s later.
        let mut clock = Ticks { t: 4.0, pauses: 0 };
        let mut t = 4.0;
        let settled = wait(
            Settler::new(Rule::default()),
            Duration::from_secs(60),
            || {
                t += 1.0;
                Some((t, sample(0.0)))
            },
            &mut clock,
            || Gate::Open,
        );
        let at = settled.at.expect("settles");
        assert!(at >= 4.0, "settle_s {at} counts the 4 s before the thread started");
    }

    #[test]
    fn a_wait_from_the_boot_call_fills_its_window_while_the_boot_runs() {
        // Busy for 2 s, quiet after; the boot returns at 9 s. Sampling from the boot call, the
        // 5 s window is quiet from 7 s, so the wait answers as soon as it may: at 9 s, not 5 s
        // after it.
        let (settled, _) = gated(9.0, 0.0..0.0, 60);
        assert_eq!(settled.at, Some(9.0));
        assert_eq!(settled.settler.trace().len(), 10, "a sample a second from 0 s");
    }

    #[test]
    fn a_burst_while_booting_or_just_after_is_still_in_the_window() {
        // A burst at 8-9 s, the boot done at 9 s: the window still holds it, so the wait answers
        // a whole window after it (9 s + 5 s), not when the gate opens.
        let (settled, _) = gated(9.0, 8.0..9.0, 60);
        assert_eq!(settled.at, Some(14.0));
        // A late burst 3 s after the window first read quiet, the gate open since 2 s: settled at
        // 7 s already. The same wait with the gate opening at 9 s waits the burst out.
        let (early, _) = gated(2.0, 10.0..11.0, 60);
        assert_eq!(early.at, Some(7.0), "a wait that may answer early answers before the burst");
        let (late, _) = gated(11.0, 10.0..11.0, 60);
        assert_eq!(late.at, Some(16.0));
    }

    #[test]
    fn the_timeout_runs_from_the_gate_and_an_abandoned_boot_stops_the_wait() {
        // Never quiet (a burst throughout); the gate opens at 20 s, the timeout is 3 s.
        let (settled, clock) = gated(20.0, 0.0..1000.0, 3);
        assert_eq!(settled.at, None);
        assert_eq!(clock.t, 23.0, "3 s after the gate opened at 20 s, not 3 s after the start");
        let mut clock = Ticks::default();
        let gone =
            wait(Settler::new(Rule::default()), Duration::from_secs(60), || Some((0.0, sample(0.0))), &mut clock, || Gate::Abandoned);
        assert!(gone.at.is_none());
        assert_eq!(clock.pauses, 0);
    }

    #[test]
    fn a_trace_lists_each_interval_and_replays_shorter_windows() {
        // A 1 s burst 3 s after the device went quiet: the 3 s window settles in the gap and
        // reads busy again at the burst; the wait's own 5 s window waits it out (11 s), and
        // 10 s doesn't settle within the trace.
        let (settled, _) = gated(2.0, 5.0..6.0, 60);
        let rule = Rule { cpu_pct: 10.0, window: Duration::from_secs(10), foreground: true };
        let mut r = json!({});
        put_trace(&mut r, &settled.settler, rule, 2.0);
        assert_eq!(r["trace"]["samples"][0], json!([0.0, null, null]));
        assert_eq!(r["trace"]["samples"][1], json!([1.0, 100.0, 0.0]));
        let replays = r["trace"]["replay"].as_array().expect("replays");
        assert_eq!(replays.iter().map(|v| v["window_s"].as_u64().expect("w")).collect::<Vec<_>>(), [3, 5, 10]);
        assert_eq!(replays[0], json!({"window_s": 3, "settled_s": 5.0, "unsettled_s": 6.0}));
        assert_eq!(replays[1], json!({"window_s": 5, "settled_s": 11.0, "unsettled_s": null}));
        assert_eq!(replays[2], json!({"window_s": 10, "settled_s": null, "unsettled_s": null}));
        assert_eq!(settled.at, Some(11.0), "the wait and its replay at its own window agree");
        assert_eq!(r["trace"]["open_s"], json!(2.0));
    }

    #[test]
    fn a_trace_replays_from_when_the_wait_could_answer() {
        // The boot returned at 9 s, a burst at 8-9 s: the wait answers at 14 s, and so does its
        // replay at 5 s from 9 s. The 3 s window, which read quiet at 5 s while the boot ran,
        // answers at 12 s, with no false settle to count.
        let (settled, _) = gated(9.0, 8.0..9.0, 60);
        let rule = Rule { cpu_pct: 10.0, window: Duration::from_secs(5), foreground: true };
        let mut r = json!({});
        put_trace(&mut r, &settled.settler, rule, 9.0);
        assert_eq!(r["trace"]["open_s"], json!(9.0));
        let replays = r["trace"]["replay"].as_array().expect("replays");
        assert_eq!(replays[0], json!({"window_s": 3, "settled_s": 12.0, "unsettled_s": null}));
        assert_eq!(replays[1], json!({"window_s": 5, "settled_s": 14.0, "unsettled_s": null}));
        assert_eq!(settled.at, Some(14.0), "the wait and its replay from the gate agree");
    }
}
