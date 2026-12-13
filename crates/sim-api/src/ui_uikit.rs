//! `ui_updates {source: "uikit"}` on iOS (#741): a running app's UIKit update cycles over a
//! window, from UIKit's and Core Animation's own signposts (`sim_core::uikit_updates`). No library
//! in the app and no relaunch: any running app, a UIKit screen or a SwiftUI one hosted in UIKit.
//!
//! One `log stream --signpost --style ndjson` in the device, for the app's process, is attached
//! before the window opens (its banner is the sign) and read until shortly after it closes; a
//! signpost counts when it ended inside the window, on the host's uptime clock. The stream is
//! started by the caller's `open`: through CoreSimulator (native) or `xcrun simctl spawn` (stock),
//! the same `log` with the same arguments, so both paths give the same lines.

use std::time::Duration;

use serde_json::{Value, json};
use sim_core::signpost::StreamClock;
use sim_core::uikit_updates::{self, Summary};

use crate::ui_trace::{Attached, LogStream, StreamTimes};

/// What a UIKit window can't see, whatever the app.
pub const LIMITS: &[&str] = &[
    "UIKit: counts the app's update cycles (UIKit `UpdateSequence` signposts: a main run loop turn with layout, display or other UI work), their time and CPU instructions (`instructionCountDelta`), stalls (the cycles UIKit logged as `UpdateCycle.Stalls`), Core Animation commits, and every other UIKit signpost kind as a node (`TableView` `CellForRow`: a cell dequeued and configured); not per view: UIKit emits no signpost per view class or `layoutSubviews`",
    "updates and passes are update cycles; frames counts Core Animation `Commit`s (transactions committed, which may exceed displayed frames); per_frame has one entry per commit with the cycles that ended since the one before",
    "SwiftUI bodies are not counted: source trace counts them",
    "nodes have no file, line or module: signposts name UIKit's work, not the app's code",
];

/// The trace source's options, refused rather than ignored: this source has no trace to keep,
/// level, relaunch or symbols.
pub fn refuse_trace_options(p: &Value) -> Result<(), String> {
    for key in ["keep_trace", "skips", "causes", "relaunch", "dsym"] {
        if p.get(key).is_some_and(|v| !v.is_null() && *v != Value::Bool(false)) {
            return Err(format!("{key} is for source trace; source uikit reads the device's signposts and has no trace"));
        }
    }
    Ok(())
}

/// A window's summary, its length in ms, and how many stream lines came after the kept text was
/// full (`ui_trace::MAX_KEPT_BYTES`): the summary counts only what came before.
pub type Measured = (Summary, f64, u64);

/// Attaches the stream `open` starts, waits `window` with `wait`, and sums the signposts of
/// process `pid` that ended between the two readings of `now_s` (seconds on the host's uptime
/// clock, which `clock` maps the stream's stamps onto). A stream that can't start, or prints
/// nothing, fails the window: without it there is nothing to count.
pub fn measure(
    pid: u32,
    window: Duration,
    clock: StreamClock,
    times: StreamTimes,
    now_s: impl Fn() -> f64,
    wait: impl FnOnce(Duration),
    open: impl FnOnce() -> Result<LogStream, String>,
) -> Result<Measured, String> {
    let attached = Attached::attach(open()?, times.ready).map_err(|e| format!("the device's log stream didn't start: {e}"))?;
    let from = now_s();
    wait(window);
    let to = now_s();
    let kept = attached.finish(times.grace, times.drain);
    Ok((uikit_updates::summarize(&kept.text, pid, clock, from, to), (to - from) * 1e3, kept.dropped))
}

/// `ui_updates`' iOS `source`, checked before the device is asked anything: an unknown source is
/// refused as one, and `backend` is refused for the sources with one path (`trace`, `instruments`).
pub fn ios_source(p: &Value) -> Result<&str, String> {
    let source = p.get("source").and_then(Value::as_str).unwrap_or("trace");
    match source {
        "uikit" => Ok(source),
        "trace" | "instruments" => {
            crate::backend::refuse_on_bypass("ui_updates", p, &format!("with source {source}"))?;
            Ok(source)
        }
        other => Err(format!(
            "source `{other}` isn't one iOS has: `trace` (SwiftUI's own graph trace; the app is launched with ui_trace) `instruments` (xctrace's SwiftUI template; a device in the default set) or `uikit` (UIKit's update cycles from the device's signposts; any running app)"
        )),
    }
}

/// The stock path's `xcrun simctl spawn <udid> log stream` child. It is always reaped: by
/// [`StockChild::stop`], or on drop when the stream ended on its own (a bad udid, no `log`, the app
/// quit) and its stop is never run, so a long-running server keeps no zombie.
#[cfg(unix)]
pub struct StockChild(Option<std::process::Child>);

#[cfg(unix)]
impl StockChild {
    pub fn new(child: std::process::Child) -> Self {
        Self(Some(child))
    }

    /// Sends SIGINT (`simctl spawn` passes it on to the device's `log`) and waits up to `drain`
    /// for the child to exit; one still running then is killed. Either way it is reaped.
    pub fn stop(mut self, drain: Duration) {
        let Some(mut child) = self.0.take() else { return };
        // Not reaped yet, so the pid is still this child's (a zombie at worst).
        if let Some(pid) = i32::try_from(child.id()).ok().and_then(rustix::process::Pid::from_raw) {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::INT);
        }
        let deadline = std::time::Instant::now() + drain;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
                Ok(None) | Err(_) => break,
            }
        }
        reap(child);
    }
}

#[cfg(unix)]
impl Drop for StockChild {
    fn drop(&mut self) {
        if let Some(child) = self.0.take() {
            reap(child);
        }
    }
}

/// Kills `child` (a no-op once it has exited) and waits for it.
#[cfg(unix)]
fn reap(mut child: std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// The window as `ui_updates`' shared shape: `framework` `uikit`, `updates` and `passes` the
/// update cycles, `frames` the commits, a node per signpost kind.
pub fn result(app: &str, s: &Summary, window_ms: f64, dropped: u64, top: usize) -> Value {
    let round = |ms: f64| (ms * 1000.0).round() / 1000.0;
    let origin = s.frames.first().map_or(0.0, |f| f.t_s);
    let nodes: Vec<Value> = s
        .rows
        .iter()
        .take(top)
        .map(|r| {
            json!({
                "name": format!("{}.{}", r.category, r.name), "subsystem": r.subsystem, "category": r.category,
                "signpost": r.name, "module": null, "app": false, "file": null, "line": null,
                "updates": r.count, "skips": null, "total_ms": round(r.total_ms), "instructions": r.instructions,
                "causes": [], "cause": null,
            })
        })
        .collect();
    let mut limits: Vec<Value> = LIMITS.iter().map(|l| json!(l)).collect();
    if s.lines == 0 {
        limits.push(json!(
            "the device's log stream delivered no UIKit or Core Animation signpost of the app: it did no UI work in the window (an idle screen), or the stream didn't pass them on"
        ));
    }
    if dropped > 0 {
        limits.push(json!(format!(
            "the window's signposts passed the {} MiB this source keeps: the {dropped} lines after it were dropped, so the counts cover only the window's start (`stream_dropped`); ask for a shorter window",
            crate::ui_trace::MAX_KEPT_BYTES >> 20
        )));
    }
    json!({
        "platform": "ios",
        "framework": "uikit",
        "source": "uikit",
        "app": app,
        "duration_ms": window_ms.max(0.0).round() as u64,
        "exact": true,
        "frames": s.commits,
        "passes": s.cycles,
        "updates": s.cycles,
        "skips": null,
        "update_ms": round(s.cycle_ms),
        "instructions": s.instructions,
        "stalls": s.stalls,
        "nodes": nodes,
        "truncated": s.rows.len().saturating_sub(top),
        "per_frame": s.frames.iter().map(|f| json!({"t_ms": round((f.t_s - origin) * 1e3), "updates": f.cycles, "update_ms": round(f.cycle_ms)})).collect::<Vec<_>>(),
        "record": null,
        "stream_dropped": dropped,
        "limits": limits,
    })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use sim_core::signpost::Timebase;

    use super::*;

    const CLOCK: StreamClock = StreamClock { timebase: Timebase { numer: 125, denom: 3 }, slept_ns: 0 };
    const MS: u64 = 24_000;
    const FAST: StreamTimes = StreamTimes { ready: Duration::from_secs(2), grace: Duration::from_millis(1), drain: Duration::from_secs(2) };

    fn cycle(pid: u32, end_ms: u64) -> String {
        format!(
            r#"{{"subsystem":"com.apple.UIKit","category":"UpdateCycle","signpostName":"UpdateSequence","signpostType":"event","signpostID":1,"processID":{pid},"machTimestamp":{},"eventMessage":"{} instructionCountDelta=100"}}"#,
            end_ms * MS,
            (end_ms - 2) * MS
        )
    }

    fn commit(pid: u32, at_ms: u64) -> String {
        format!(
            r#"{{"subsystem":"com.apple.coreanimation","category":"Transaction","signpostName":"Commit","signpostType":"event","signpostID":2,"processID":{pid},"machTimestamp":{},"eventMessage":"{} seed=1"}}"#,
            at_ms * MS,
            (at_ms - 1) * MS
        )
    }

    /// A stream that prints `text` and ends, noting whether it was stopped.
    fn stream(text: String, stopped: Arc<AtomicBool>) -> LogStream {
        LogStream {
            reader: Box::new(std::io::Cursor::new(format!("Filtering the log data using \"...\"\n{text}"))),
            stop: Box::new(move || stopped.store(true, Ordering::SeqCst)),
        }
    }

    #[test]
    fn counts_what_ended_inside_the_window() {
        let lines = [cycle(7, 900), cycle(7, 1010), commit(7, 1012), cycle(7, 1030), commit(7, 1031), cycle(8, 1020), cycle(7, 2500)];
        // The window is 1.0 s to 2.0 s on the uptime clock.
        let now = Cell::new(1.0);
        let (s, ms, dropped) = measure(
            7,
            Duration::from_secs(1),
            CLOCK,
            FAST,
            || now.get(),
            |_| now.set(2.0),
            || Ok(stream(lines.join("\n"), Arc::default())),
        )
        .expect("measured");
        assert_eq!((s.cycles, s.commits, s.instructions), (2, 2, Some(200)));
        assert!((ms - 1000.0).abs() < 1e-9);
        assert_eq!(dropped, 0);
        let r = result("com.apple.Preferences", &s, ms, dropped, 50);
        assert_eq!(
            (r["framework"].as_str(), r["source"].as_str(), r["updates"].as_u64(), r["frames"].as_u64()),
            (Some("uikit"), Some("uikit"), Some(2), Some(2))
        );
        assert_eq!((r["duration_ms"].as_u64(), r["update_ms"].as_f64()), (Some(1000), Some(4.0)));
        assert_eq!(r["per_frame"], json!([{"t_ms": 0.0, "updates": 1, "update_ms": 2.0}, {"t_ms": 19.0, "updates": 1, "update_ms": 2.0}]));
        let names: Vec<&str> = r["nodes"].as_array().expect("nodes").iter().filter_map(|n| n["name"].as_str()).collect();
        // As many commits as cycles: the longer in all goes first.
        assert_eq!(names, ["UpdateCycle.UpdateSequence", "Transaction.Commit"]);
        assert_eq!((&r["nodes"][0]["instructions"], &r["instructions"], &r["stalls"]), (&json!(200), &json!(200), &json!(0)));
        assert_eq!(result("a", &s, ms, 0, 1)["truncated"], json!(1));
        assert_eq!(r["stream_dropped"], json!(0));
    }

    #[test]
    fn the_trace_sources_options_are_refused() {
        assert_eq!(refuse_trace_options(&json!({"app": "a", "keep_trace": false, "dsym": null})), Ok(()));
        for key in ["keep_trace", "skips", "causes", "relaunch"] {
            assert!(refuse_trace_options(&json!({ key: true })).expect_err(key).contains("source trace"), "{key}");
        }
        assert!(refuse_trace_options(&json!({"dsym": "/x.dSYM"})).is_err());
    }

    #[test]
    fn an_idle_app_counts_nothing_and_says_why() {
        let now = Cell::new(1.0);
        let (s, ms, dropped) =
            measure(7, Duration::from_secs(1), CLOCK, FAST, || now.get(), |_| now.set(2.0), || Ok(stream(String::new(), Arc::default())))
                .expect("measured");
        let r = result("com.apple.Preferences", &s, ms, dropped, 50);
        assert_eq!((r["updates"].as_u64(), r["frames"].as_u64(), r["nodes"].as_array().map(Vec::len)), (Some(0), Some(0), Some(0)));
        assert!(r["limits"].as_array().expect("limits").iter().any(|l| l.as_str().is_some_and(|l| l.contains("idle screen"))));
    }

    #[test]
    fn a_stream_that_fails_or_says_nothing_fails_the_window() {
        let err = measure(7, Duration::ZERO, CLOCK, FAST, || 0.0, |_| {}, || Err("no log in the device".into())).expect_err("no stream");
        assert_eq!(err, "no log in the device");
        let stopped = Arc::new(AtomicBool::new(false));
        let silent = LogStream {
            reader: Box::new(std::io::Cursor::new(Vec::new())),
            stop: {
                let stopped = stopped.clone();
                Box::new(move || stopped.store(true, Ordering::SeqCst))
            },
        };
        let err = measure(7, Duration::ZERO, CLOCK, FAST, || 0.0, |_| {}, || Ok(silent)).expect_err("silent");
        assert!(err.contains("didn't start"), "{err}");
    }

    #[test]
    fn the_stream_is_stopped_after_the_window() {
        let stopped = Arc::new(AtomicBool::new(false));
        // A stream whose output stays open until it is stopped: the stop must run.
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        struct Open(std::sync::mpsc::Receiver<()>, bool);
        impl std::io::Read for Open {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if !self.1 {
                    self.1 = true;
                    let banner = b"Filtering the log data\n";
                    buf[..banner.len()].copy_from_slice(banner);
                    return Ok(banner.len());
                }
                let _ = self.0.recv();
                Ok(0)
            }
        }
        let s = stopped.clone();
        let open = LogStream {
            reader: Box::new(Open(rx, false)),
            stop: Box::new(move || {
                s.store(true, Ordering::SeqCst);
                let _ = tx.send(());
            }),
        };
        measure(7, Duration::ZERO, CLOCK, FAST, || 0.0, |_| {}, || Ok(open)).expect("measured");
        assert!(stopped.load(Ordering::SeqCst));
    }

    #[test]
    fn a_stream_past_the_cap_keeps_its_start_and_counts_the_rest() {
        let lines: Vec<String> = (0..10).map(|i| cycle(7, 1000 + i)).collect();
        let cap = lines[0].len() * 3 + 3;
        let attached = Attached::attach_capped(stream(lines.join("\n"), Arc::default()), FAST.ready, cap).expect("attached");
        let kept = attached.finish(FAST.grace, FAST.drain);
        assert_eq!((kept.text.lines().count(), kept.dropped), (3, 7));
        assert!(kept.text.len() <= cap);
        let s = uikit_updates::summarize(&kept.text, 7, CLOCK, 0.0, 10.0);
        let r = result("a", &s, 1000.0, kept.dropped, 50);
        assert_eq!((r["updates"].as_u64(), r["stream_dropped"].as_u64()), (Some(3), Some(7)));
        assert!(
            r["limits"].as_array().expect("limits").iter().any(|l| l.as_str().is_some_and(|l| l.contains("7 lines after it were dropped")))
        );
    }

    #[test]
    fn an_unknown_source_is_refused_as_one_even_with_a_backend() {
        for backend in [None, Some("stock"), Some("native")] {
            let p = json!({"app": "a", "source": "bogus", "backend": backend});
            assert!(ios_source(&p).expect_err("bogus").contains("source `bogus` isn't one iOS has"), "{backend:?}");
        }
        assert_eq!(ios_source(&json!({"source": "uikit", "backend": "stock"})), Ok("uikit"));
        assert_eq!(ios_source(&json!({"app": "a"})), Ok("trace"));
        for source in ["trace", "instruments"] {
            let err = ios_source(&json!({"source": source, "backend": "native"})).expect_err(source);
            assert!(err.contains("has one path"), "{err}");
        }
    }

    /// Whether `pid` is still a process (a zombie counts): false once it has been reaped.
    #[cfg(unix)]
    fn exists(pid: u32) -> bool {
        let pid = rustix::process::Pid::from_raw(i32::try_from(pid).expect("pid")).expect("a pid");
        rustix::process::test_kill_process(pid).is_ok()
    }

    #[cfg(unix)]
    fn sh(script: &str) -> std::process::Child {
        std::process::Command::new("/bin/sh")
            .args(["-c", script])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("sh")
    }

    #[cfg(unix)]
    #[test]
    fn a_stock_stream_that_ends_on_its_own_is_reaped() {
        // The stream prints its banner and exits: the window ends with its stop unrun, and the
        // child it owned must still be waited for.
        let mut child = sh("echo 'Filtering the log data'");
        let pid = child.id();
        let reader = child.stdout.take().expect("stdout");
        let guard = StockChild::new(child);
        let open = LogStream { reader: Box::new(reader), stop: Box::new(move || guard.stop(Duration::from_secs(5))) };
        let now = Cell::new(1.0);
        // The window outlasts the child, so its output has ended by the time it closes.
        measure(7, Duration::ZERO, CLOCK, FAST, || now.get(), |_| std::thread::sleep(Duration::from_millis(300)), || Ok(open))
            .expect("measured");
        assert!(!exists(pid), "pid {pid} was left a zombie");
        // A stream that ends before its banner is reaped too.
        let mut child = sh("exit 3");
        let pid = child.id();
        let reader = child.stdout.take().expect("stdout");
        let guard = StockChild::new(child);
        let open = LogStream { reader: Box::new(reader), stop: Box::new(move || guard.stop(Duration::from_secs(5))) };
        let err = measure(7, Duration::ZERO, CLOCK, FAST, || 0.0, |_| {}, || Ok(open)).expect_err("no banner");
        assert!(err.contains("ended before it printed anything"), "{err}");
        assert!(!exists(pid), "pid {pid} was left a zombie");
    }

    #[cfg(unix)]
    #[test]
    fn a_stock_stop_is_bounded_by_the_drain_then_kills() {
        // A child that ignores SIGINT (a wedged simctl): the stop gives up after `drain`, kills
        // and reaps it.
        let mut child = sh("trap '' INT; echo ready; exec sleep 30");
        let pid = child.id();
        // The trap is set once it has printed.
        let mut ready = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(child.stdout.take().expect("stdout")), &mut ready).expect("ready");
        assert_eq!(ready, "ready\n");
        let started = std::time::Instant::now();
        StockChild::new(child).stop(Duration::from_millis(200));
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(200) && took < Duration::from_secs(5), "{took:?}");
        assert!(!exists(pid), "pid {pid} was left running or a zombie");
        // One that honors SIGINT exits well before the drain.
        let child = sh("exec sleep 30");
        let pid = child.id();
        let started = std::time::Instant::now();
        StockChild::new(child).stop(Duration::from_secs(10));
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        assert!(!exists(pid));
    }
}
