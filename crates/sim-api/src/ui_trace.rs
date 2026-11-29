//! `ui_updates` on iOS, source `trace`: SwiftUI's dependency graph (AttributeGraph) traces its own
//! updates for a window, and `sim_core::agtrace` reads the file into per-view body counts.
//!
//! Tracing has to be asked for from inside the app, so `launch {ui_trace: true}` inserts a small
//! library (`native/uitrace.c`, built on first use for the device's simulator SDK). It does nothing
//! until asked. A simulator app's files are the host's, so the two talk through files in
//! `$TMPDIR/simee-uitrace/` of the app: this side renames `<pid>.cmd` into place (`start`, `stop`),
//! the library answers in `<pid>.ack`, and between the two AttributeGraph writes
//! `<pid>-NNNN.ag-trace`. [`Control`] is this side of that, and has no device in it: the tests run
//! it against a thread that plays the library.
//!
//! The window is the trace's own: it begins when the app starts tracing and ends when it stops, on
//! the app's clock, so the wait for an answer is not part of what is measured.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::agtrace::{self, Summary};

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

/// What the measurement can't see, whatever the app.
const TRACE_LIMITS: &[&str] = &[
    "skips: SwiftUI doesn't count the bodies it decided not to evaluate",
    "frames: the trace has update passes, not the frames the app drew",
    "causes: the trace's edges aren't decoded; source `instruments` reports causes",
    "names carry no module: types of one name (an app's and SwiftUI's own) are one row",
    "no source locations: a trace has type names only",
];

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

    /// Sends one command and waits for its answer.
    fn send(&self, command: &str, timeout: Duration) -> Result<(), String> {
        let (cmd, ack, staged) = (self.file(".cmd"), self.file(".ack"), self.file(".cmd.new"));
        let _ = fs::remove_file(&ack);
        fs::write(&staged, format!("{command}\n"))
            .and_then(|()| fs::rename(&staged, &cmd))
            .map_err(|e| format!("{}: {e}", cmd.display()))?;
        let began = Instant::now();
        loop {
            if let Ok(answer) = fs::read_to_string(&ack) {
                let _ = fs::remove_file(&ack);
                let answer = answer.trim();
                return match answer.strip_prefix(command).map(str::trim) {
                    Some("ok") => Ok(()),
                    Some(why) => Err(why.strip_prefix("error: ").unwrap_or(why).to_owned()),
                    None => Err(format!("the app's tracer answered `{answer}` to `{command}`")),
                };
            }
            if began.elapsed() >= timeout {
                let _ = fs::remove_file(&cmd);
                return Err(format!(
                    "the app didn't answer `{command}` within {} s: its main thread is busy, or it has exited",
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

    /// Starts a trace. A trace left running by a window that never ended (its caller went away) is
    /// stopped first, and traces left behind are removed.
    pub fn start(&self) -> Result<(), String> {
        match self.send("start", START_TIMEOUT) {
            Err(why) if why == "already tracing" => {
                self.send("stop", STOP_TIMEOUT)?;
                for stale in self.traces() {
                    let _ = fs::remove_file(stale);
                }
                self.send("start", START_TIMEOUT)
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

/// Traces the process for `window` and reads the trace (which is then removed). `wait` sleeps: the
/// caller's, so a test doesn't.
pub fn measure(control: &Control, window: Duration, wait: impl FnOnce(Duration)) -> Result<Summary, String> {
    control.start()?;
    wait(window);
    let trace = control.stop()?;
    let read = fs::File::open(&trace).map_err(|e| e.to_string()).and_then(|f| agtrace::summarize(f, None).map_err(|e| e.to_string()));
    let _ = fs::remove_file(&trace);
    read.map_err(|e| format!("{}: {e}", trace.display()))
}

/// Why an app that isn't traced can't be measured, and what to do.
pub fn not_traced(app: &str) -> String {
    format!(
        "`{app}` wasn't launched with the tracer, and SwiftUI's tracing can only be started from inside the app: \
         launch {{bundle_id: \"{app}\", ui_trace: true}} (it restarts the app), then ask again"
    )
}

/// What the app's tracer said when it couldn't start, in the caller's terms.
pub fn refused(app: &str, why: &str) -> String {
    if why.contains("AttributeGraph is not loaded") {
        format!("`{app}` has no SwiftUI in its process (AttributeGraph isn't loaded), so there are no view bodies to count")
    } else {
        format!("`{app}`: {why}")
    }
}

/// The `UiUpdates` result (docs/research/ui-updates.md) for a summary: `source` `trace` or
/// `instruments`, `window_ms` the measured window, at most `top` nodes.
pub fn result(source: &str, app: &str, summary: &Summary, window_ms: f64, top: usize, limits: &[&str]) -> Value {
    let origin = summary.timeline.first().map_or(0.0, |p| p.t_s).min(summary.first_s.unwrap_or(f64::MAX));
    let mut frames: Vec<(f64, u32, f64)> = Vec::new();
    for pass in &summary.timeline {
        match frames.last_mut() {
            Some(frame) if pass.t_s - frame.0 < FRAME_GAP_S => {
                frame.1 += pass.updates;
                frame.2 += pass.update_ms;
            }
            _ => frames.push((pass.t_s, pass.updates, pass.update_ms)),
        }
    }
    let round = |ms: f64| (ms * 1000.0).round() / 1000.0;
    let nodes: Vec<Value> = summary
        .views
        .iter()
        .take(top)
        .map(|v| {
            json!({
                "name": v.name, "file": null, "line": null, "updates": v.updates, "skips": null,
                "total_ms": round(v.total_ms), "causes": v.causes,
            })
        })
        .collect();
    json!({
        "platform": "ios",
        "framework": "swiftui",
        "source": source,
        "app": app,
        "duration_ms": window_ms.max(0.0).round() as u64,
        "exact": true,
        "frames": null,
        "passes": summary.passes,
        "updates": summary.updates,
        "skips": null,
        "update_ms": round(summary.update_ms),
        "nodes": nodes,
        "truncated": summary.views.len().saturating_sub(top),
        "per_frame": frames.iter().map(|(t, updates, ms)| json!({"t_ms": round((t - origin) * 1000.0), "updates": updates, "update_ms": round(*ms)})).collect::<Vec<_>>(),
        "record": null,
        "limits": limits,
    })
}

/// The result of a trace window.
pub fn trace_result(app: &str, summary: &Summary, top: usize) -> Value {
    let window_ms = match (summary.first_s, summary.last_s) {
        (Some(first), Some(last)) => (last - first) * 1000.0,
        _ => 0.0,
    };
    result("trace", app, summary, window_ms, top, TRACE_LIMITS)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    /// A trace the library made in the sample app (`sim_core::agtrace`'s window fixture).
    const TRACE: &[u8] = include_bytes!("../../sim-core/testdata/agtrace-updates-sample-window-ios27.2.ag-trace");

    /// Plays the library for `pid` in `dir`: answers command files the way `native/uitrace.c` does,
    /// and writes `TRACE` when a trace is stopped. `loaded` is whether the process has SwiftUI.
    struct FakeApp {
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<Vec<String>>>,
    }

    impl FakeApp {
        fn start(dir: &Path, pid: i32, swiftui: bool, tracing: bool) -> Self {
            fs::create_dir_all(dir).expect("dir");
            fs::write(dir.join(format!("{pid}.ready")), "1\n").expect("ready");
            let stop = Arc::new(AtomicBool::new(false));
            let (dir, flag) = (dir.to_owned(), stop.clone());
            let thread = std::thread::spawn(move || {
                let (mut tracing, mut seen, mut number) = (tracing, Vec::new(), 0);
                while !flag.load(Ordering::Relaxed) {
                    let cmd = dir.join(format!("{pid}.cmd"));
                    let Ok(text) = fs::read_to_string(&cmd) else {
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    };
                    let _ = fs::remove_file(&cmd);
                    let command = text.trim().to_owned();
                    let answer = match (command.as_str(), swiftui, tracing) {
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

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("simee-uitrace-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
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
        let summary = measure(&control, Duration::from_secs(3), |d| waited = Some(d)).expect("measured");
        assert_eq!(waited, Some(Duration::from_secs(3)));
        assert_eq!(app.finish(), ["start", "stop"]);
        assert_eq!(summary.views.iter().find(|v| v.name == "CounterLabel").map(|v| v.updates), Some(12));
        // The command, its answer and the trace are gone; the library's own file stays.
        assert_eq!(names(&dir), ["41.ready"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_trace_left_running_is_stopped_first() {
        let dir = temp("stale");
        fs::create_dir_all(&dir).expect("dir");
        fs::write(dir.join("42-0001.ag-trace"), b"left over").expect("stale trace");
        let app = FakeApp::start(&dir, 42, true, true);
        let control = Control::new(&dir, 42);
        measure(&control, Duration::ZERO, |_| {}).expect("measured");
        assert_eq!(app.finish(), ["start", "stop", "start", "stop"]);
        assert_eq!(names(&dir), ["42.ready"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_app_without_the_tracer_or_without_swiftui_is_refused_with_the_fix() {
        let dir = temp("refused");
        fs::create_dir_all(&dir).expect("dir");
        let absent = Control::new(&dir, 7);
        assert_eq!(absent.ready(), Ok(false));
        assert!(not_traced("com.example.app").contains("launch {bundle_id: \"com.example.app\", ui_trace: true}"));
        fs::write(dir.join("7.ready"), "2\n").expect("ready");
        assert!(absent.ready().expect_err("protocol").contains("protocol 2"));

        let app = FakeApp::start(&dir, 43, false, false);
        let why = measure(&Control::new(&dir, 43), Duration::ZERO, |_| {}).expect_err("not SwiftUI");
        assert_eq!(why, "AttributeGraph is not loaded in this process (not a SwiftUI app)");
        assert!(refused("com.example.app", &why).contains("has no SwiftUI in its process"));
        assert_eq!(refused("a", "boom"), "`a`: boom");
        assert_eq!(app.finish(), ["start"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_app_that_never_answers_times_out_and_the_command_is_withdrawn() {
        let dir = temp("silent");
        fs::create_dir_all(&dir).expect("dir");
        let control = Control::new(&dir, 44);
        let why = control.send("start", Duration::from_millis(30)).expect_err("no answer");
        assert!(why.contains("didn't answer `start` within 0.03 s"), "{why}");
        assert_eq!(names(&dir), Vec::<String>::new());
        // An answer to something else is not taken for this command's.
        fs::write(dir.join("44.ack"), "stop ok\n").expect("ack");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sweeps_what_dead_processes_left() {
        let dir = temp("sweep");
        fs::create_dir_all(&dir).expect("dir");
        for name in ["10.ready", "10.ack", "10-0001.ag-trace", "11.ready", "12.ready", "notes.txt"] {
            fs::write(dir.join(name), b"x").expect("file");
        }
        Control::new(&dir, 12).sweep(|pid| pid == 11);
        assert_eq!(names(&dir), ["11.ready", "12.ready", "notes.txt"]);
        let _ = fs::remove_dir_all(&dir);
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
        // Nothing measured is still a result.
        let empty = trace_result("a", &Summary::default(), 50);
        assert_eq!(
            (empty["updates"].as_u64(), empty["duration_ms"].as_u64(), empty["nodes"].as_array().map(Vec::len)),
            (Some(0), Some(0), Some(0))
        );
    }
}
