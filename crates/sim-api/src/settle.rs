//! The settle wait's API side: its options, result and wait loop. The rule, the tree walk and
//! [`Settler`] are pure logic in `sim_core::settle`, re-exported here for both platforms.
//!
//! An Android device's tree is the guest's own processes, read over adb (`sim_android::settle`):
//! the same [`Rule`], [`Settler`] and result (`options`, `put_load`), sampled by `wait`.

use std::time::Duration;

use serde_json::{Value, json};

pub use sim_core::settle::{
    Cpu, Entry, IOS_SAMPLE_EVERY, Load, Mark, Procs, Replay, Rule, Settler, Tree, default_concurrency, default_settle_timeout, replay, tree,
};

use crate::params::{opt_bool, opt_u64};

/// The settle rule from `prefix` + `cpu_pct`, `window_s` and `foreground` (the defaults where
/// absent): `settle_` for `boot` and `boot_many`, none for `settle`. The same on both platforms.
pub(crate) fn rule(p: &Value, prefix: &str) -> Result<Rule, String> {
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
pub(crate) fn options(p: &Value) -> Result<(Rule, Duration), String> {
    let rule = rule(p, "")?;
    Ok((rule, opt_u64(p, "timeout_s").map_or_else(|| default_settle_timeout(1), Duration::from_secs)))
}

/// [`options`] for an Android guest: in software mode (`software`) the CPU threshold the caller
/// didn't give is [`sim_core::settle::SOFTWARE_CPU_PCT`] (#4389).
pub(crate) fn options_for(p: &Value, software: bool) -> Result<(Rule, Duration), String> {
    let (rule, timeout) = options(p)?;
    let explicit = !matches!(p.get("cpu_pct"), None | Some(Value::Null));
    Ok((if software { rule.for_software(explicit) } else { rule }, timeout))
}

/// [`not_settled`] naming the busiest process the wait saw (`name (pid) N % of a core`), when it knows.
pub(crate) fn not_settled_busiest(settler: &Settler, rule: Rule, timeout: Duration, busiest: Option<(String, i32, f64)>) -> String {
    let base = not_settled(settler, rule, timeout);
    match busiest {
        Some((name, pid, pct)) => format!("{base}; the busiest process was {name} (pid {pid}, {pct:.0} % of a core)"),
        None => base,
    }
}

/// Why a wait that ran out of time didn't settle.
pub(crate) fn not_settled(settler: &Settler, rule: Rule, timeout: Duration) -> String {
    let what = if rule.foreground { " in the foreground" } else { "" };
    let pct = settler.load().map_or_else(|| "no process tree".to_owned(), |l| format!("{:.0} % of a core{what}", l.judged_pct(&rule)));
    format!("device did not settle within {}s ({pct} over the last {}s)", timeout.as_secs(), rule.window.as_secs())
}

/// A settle wait's last figures: processes, and CPU over the window (all of it, and the
/// background-QoS and foreground parts); and the CPU seconds the tree used over the whole wait
/// (from the boot when the wait followed one).
pub(crate) fn put_load(result: &mut Value, settler: &Settler) {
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
pub(crate) fn round(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// How a settle wait ended: `at` seconds after it started, or `None` when it ran out of time;
/// the settler holds the last CPU figure and process count either way.
pub(crate) struct Settled {
    pub at: Option<f64>,
    pub settler: Settler,
}

/// A settle wait's clock: seconds from any origin, and the pause between two samples.
pub(crate) trait Clock {
    fn now(&mut self) -> f64;
    fn pause(&mut self);
}

/// The host's clock from `start`, sampling every `every` (1 s over adb; iOS's
/// [`IOS_SAMPLE_EVERY`]).
pub(crate) struct Host {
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
pub(crate) enum Gate {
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
pub(crate) fn wait(
    mut settler: Settler,
    timeout: Duration,
    mut sample: impl FnMut() -> Option<(f64, Tree)>,
    clock: &mut impl Clock,
    mut gate: impl FnMut() -> Gate,
) -> Settled {
    let mut opened: Option<f64> = None;
    loop {
        let g = gate();
        if g == Gate::Abandoned {
            return Settled { at: None, settler };
        }
        if g == Gate::Open && opened.is_none() {
            opened = Some(clock.now());
        }
        if let Some((t, tree)) = sample()
            && settler.push(t, tree)
            && opened.is_some()
        {
            return Settled { at: Some(clock.now()), settler };
        }
        if opened.is_some_and(|o| clock.now() - o >= timeout.as_secs_f64()) {
            return Settled { at: None, settler };
        }
        clock.pause();
    }
}

/// A [`Settler`] for `rule`: [`Settler::since_boot`] for a device this call booted, and
/// [`Settler::traced`] when the caller asked for the samples (`settle_trace`).
pub(crate) fn settler(rule: Rule, since_boot: bool, traced: bool) -> Settler {
    let s = if since_boot { Settler::since_boot(rule) } else { Settler::new(rule) };
    if traced { s.traced() } else { s }
}

/// The windows a trace is replayed at besides the rule's own: the 5 s window #2184 measures and
/// a shorter one, to show how close a late burst came.
const REPLAY_WINDOWS: [u64; 3] = [3, 5, 10];

/// `settle_trace`'s result: the samples, as `[t, cpu_pct, background_cpu_pct]` over the interval
/// each one ends (the first: `[t, null, null]`), on the sampler's clock (iOS: seconds from the boot
/// call, like `settle_s`; Android `settle`: the guest's uptime, not `settle_s`'s clock), and
/// the rule replayed at [`REPLAY_WINDOWS`] and its own window: where each would have settled,
/// and when a whole window of that length read busy again after that (a false settle). `open_s`
/// is when the wait could first answer, on the same clock (a boot's: once the boot and its
/// profile returned; 0 for `settle`), so each replay's `settled_s` is what a wait with that
/// window would have reported.
pub(crate) fn put_trace(result: &mut Value, settler: &Settler, rule: Rule, open_s: f64) {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A device's tree with SpringBoard and `cpu` s of CPU used.
    fn sample(cpu: f64) -> Tree {
        Tree { cpu: [(110, Cpu { total_s: cpu, background_s: 0.0 })].into(), springboard: true }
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
        let e = not_settled_busiest(
            &Settler::new(Rule::default()),
            Rule::default(),
            Duration::from_secs(60),
            Some(("dex2oat".into(), 7, 41.6)),
        );
        assert!(e.ends_with("; the busiest process was dex2oat (pid 7, 42 % of a core)"), "{e}");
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
        let tree = |total_s, background_s| Tree { cpu: [(1, Cpu { total_s, background_s })].into(), springboard: true };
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
