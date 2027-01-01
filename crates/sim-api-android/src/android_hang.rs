//! `hang_watch` on Android (#184): the system's own ANR, caught the moment ActivityManager logs it.
//! A watch polls the `ActivityManager` tag of `logcat` for `ANR in <package>` (what `sim_guest::anr`
//! reads; ANRs already in the buffer when the watch starts aren't events), then pulls the main
//! thread's stack from the trace ART wrote to `/data/anr` (readable on a rooted image only) or
//! from the DropBox `*_anr` entry that follows within seconds, and keeps one `{kind: "hang",
//! stack}` event. The same entry is in `crash_reports` and `failures_watch`. The bookkeeping (events,
//! `since`, stop) is `ios_hang::Watches`.
//!
//! With `threshold_ms` (500 to 4999) the watch also finds a stall under the system's 5 s (longer where `ro.hw_timeout_multiplier` says so), no root
//! needed: every `sim_guest::thread_stall::interval` (a quarter to a whole second, half the threshold)
//! one `adb shell sh` reads the main thread's `stat`, `schedstat` and `wchan`, and
//! `thread_stall::Detector` turns the readings into one `{kind: "hang", source: "stall"}` event per
//! stall. That is the only added cost: no logcat read is added, and a responsive app costs the one
//! call per interval (at most four a second, a `cat` of three small files each). The event has no
//! stack (dumping a thread's stack needs root); a stall that lasts to the system's ANR gets the
//! ANR event with its stack as well.

use std::collections::HashSet;
use std::sync::LazyLock;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_android::apps::Adb;
use sim_android::procs::ExecLimits;
use sim_guest::anr::{self, LogAnr};
use sim_guest::dropbox::Kind;
use sim_guest::thread_stall::{self, Detector, Read};

use crate::ios_hang::{Action, Sink, Target, Watches};
use crate::params::str_param;

static WATCHES: LazyLock<Watches> = LazyLock::new(Default::default);

/// A logcat read is small (one tag at error level); a trace or a dump can be megabytes.
const LOG: ExecLimits = ExecLimits { timeout: Duration::from_secs(15), max_bytes: 4 << 20 };
const DUMP: ExecLimits = ExecLimits { timeout: Duration::from_secs(30), max_bytes: 16 << 20 };

/// How the watcher paces itself and where it looks, so a test can run it fast on a fake guest.
#[derive(Clone)]
pub struct Timing {
    /// Between logcat reads.
    pub poll: Duration,
    /// How long after the `ANR in` line to look for the trace or the DropBox entry, and how often.
    pub stack_wait: Duration,
    pub stack_poll: Duration,
    /// The guest's ANR timeout for an input event, what an ANR's `threshold_ms` says.
    pub system_anr_ms: u64,
    /// Where ART writes traces.
    pub anr_dir: String,
    /// Between main-thread readings; `None` is `thread_stall::interval` of the threshold.
    pub stall_interval: Option<Duration>,
    /// Where the guest's `/proc` and its cgroup v2 root are.
    pub proc_dir: String,
    pub cgroup_dir: String,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            poll: Duration::from_secs(2),
            stack_wait: Duration::from_secs(20),
            stack_poll: Duration::from_secs(1),
            system_anr_ms: thread_stall::system_anr_ms(""),
            anr_dir: "/data/anr".into(),
            stall_interval: None,
            proc_dir: "/proc".into(),
            cgroup_dir: "/sys/fs/cgroup".into(),
        }
    }
}

/// `hang_watch` on the running device `d`.
pub fn call(android: &sim_android::Android, d: &sim_android::Device, p: &Value) -> Result<Value, String> {
    let udid = d.info.udid.as_str();
    let pid_param = p.get("pid").and_then(Value::as_i64);
    let resolve = || WATCHES.resolve(udid, pid_param.and_then(|n| i32::try_from(n).ok()), str_param(p, "bundle_id"));
    // Android's threshold is its own (under the system's ANR), checked before the iOS one.
    let (stall, system_anr_ms) = if str_param(p, "action").unwrap_or("start") == "start" {
        let given = match p.get("threshold_ms").filter(|v| !v.is_null()) {
            None => None,
            Some(v) => Some(v.as_i64().ok_or("threshold_ms must be an integer number of milliseconds")?),
        };
        let system = guest_anr_ms(&d.adb(android)?);
        (thread_stall::threshold(given, system)?, system)
    } else {
        (None, thread_stall::system_anr_ms(""))
    };
    match crate::ios_hang::action(p)? {
        Action::Start { .. } => {
            let adb = d.adb(android)?;
            let t = adb.mem_target(str_param(p, "bundle_id"), pid_param)?;
            let package = t.package.ok_or_else(|| format!("{} is no app's process: `hang_watch` watches an app's ANRs", t.process))?;
            start(&WATCHES, udid, adb, &package, t.pid, stall, Timing { system_anr_ms, ..Timing::default() })
        }
        Action::Status { since } => WATCHES.status(udid, resolve()?, since),
        Action::Stop => WATCHES.stop(udid, resolve()?),
    }
}

/// The guest's ANR timeout for an input event: Android's own where the property can't be read.
fn guest_anr_ms(adb: &Adb) -> u64 {
    let prop = adb.exec("getprop", &["ro.hw_timeout_multiplier".to_owned()], &[], LOG).map(|ran| ran.stdout);
    thread_stall::system_anr_ms(prop.as_deref().unwrap_or_default())
}

/// Starts the watch of `package`'s ANRs, whose process now is `pid`. The logcat read that marks
/// what is already there happens here, so an ANR after this call returns is never missed. `stall`
/// is the threshold of the main-thread stall watch, when there is one.
fn start(watches: &Watches, device: &str, adb: Adb, package: &str, pid: i32, stall: Option<u64>, timing: Timing) -> Result<Value, String> {
    let mut seen = HashSet::new();
    for a in read_log(&adb, package)? {
        seen.insert(key(&a));
    }
    let target = Target { pid, bundle_id: Some(package.to_owned()), threshold_ms: stall.unwrap_or(timing.system_anr_ms) };
    // What the device already holds of earlier ANRs (an app that ANRed before the watch started and
    // was told to wait) is never the stack of a later one, even of the same pid.
    let mut used = HashSet::new();
    if let Ok((entries, _)) = crate::android_crash::entries(&adb, Some(package), DUMP) {
        used.extend(entries.iter().filter(|e| e.kind == Kind::Anr).map(|e| (e.time.clone(), e.tag.clone())));
    }
    if let Some((name, _)) = newest_trace(&adb, &timing.anr_dir) {
        used.insert((name, "trace".to_owned()));
    }
    let package = package.to_owned();
    let stall = stall.map(|threshold_ms| Stalls { pid, threshold_ms, detector: Detector::new(threshold_ms) });
    watches.spawn(device, target, move |stopped, sink| watch(&adb, &package, seen, used, stall, &timing, stopped, sink))
}

fn key(a: &LogAnr) -> (String, String) {
    (a.at.clone(), a.package.clone())
}

/// `package`'s ANRs in the device's log, oldest first.
fn read_log(adb: &Adb, package: &str) -> Result<Vec<LogAnr>, String> {
    let args = ["-d", "-v", "threadtime", "ActivityManager:E", "*:S"].map(str::to_owned);
    let ran = adb.exec("logcat", &args, &[], LOG)?;
    if ran.exit_code.is_some_and(|c| c != 0) && ran.stdout.trim().is_empty() {
        return Err(format!("logcat failed: {}", ran.stderr.trim()));
    }
    Ok(anr::parse_log(&ran.stdout).into_iter().filter(|a| a.package == package).collect())
}

/// The main-thread stall watch of one app.
struct Stalls {
    pid: i32,
    threshold_ms: u64,
    detector: Detector,
}

#[allow(clippy::too_many_arguments)]
fn watch(
    adb: &Adb,
    package: &str,
    mut seen: HashSet<(String, String)>,
    mut used: HashSet<(String, String)>,
    mut stall: Option<Stalls>,
    timing: &Timing,
    stopped: &Receiver<()>,
    sink: &Sink,
) {
    let begun = Instant::now();
    let mut next_log = Instant::now() + timing.poll;
    loop {
        let tick = match &stall {
            Some(s) => timing.stall_interval.unwrap_or_else(|| thread_stall::interval(s.threshold_ms)).min(timing.poll),
            None => timing.poll,
        };
        if !matches!(stopped.recv_timeout(tick), Err(RecvTimeoutError::Timeout)) {
            return;
        }
        if let Some(s) = stall.as_mut() {
            match read_thread(adb, s.pid, timing) {
                // The app exited: its ANR lines may still come, its thread can't be read again.
                Some(Read::Gone) => stall = None,
                Some(Read::Thread(poll)) => {
                    let at_ms = begun.elapsed().as_millis() as u64;
                    if let Some(h) = s.detector.observe(at_ms, poll) {
                        sink.emit(stall_event(package, s, &h, timing.system_anr_ms));
                    }
                }
                // A failed or torn read is tried again next interval.
                Some(Read::Unreadable) | None => {}
            }
        }
        if Instant::now() < next_log {
            continue;
        }
        next_log = Instant::now() + timing.poll;
        // A failed read (the device is rebooting) is tried again next poll.
        let Ok(anrs) = read_log(adb, package) else { continue };
        for a in anrs.into_iter().filter(|a| seen.insert(key(a))) {
            let Some(found) = find_stack(adb, &a, timing, &mut used, stopped) else { return };
            sink.emit(event(package, &a, found, timing.system_anr_ms));
        }
    }
}

/// One reading of the main thread of `pid`; `None` when adb failed.
fn read_thread(adb: &Adb, pid: i32, timing: &Timing) -> Option<Read> {
    let args = ["-c", thread_stall::POLL_SCRIPT, "sh", &pid.to_string(), &timing.proc_dir, &timing.cgroup_dir].map(str::to_owned);
    let ran = adb.exec("sh", &args, &[], LOG).ok()?;
    Some(thread_stall::parse_poll(&ran.stdout))
}

fn stall_event(package: &str, s: &Stalls, h: &thread_stall::Stall, system_ms: u64) -> Value {
    json!({
        "kind": "hang", "source": "stall", "stall_kind": h.kind.name(), "pid": s.pid, "bundle_id": package,
        "threshold_ms": s.threshold_ms, "stalled_ms": h.stalled_ms, "at_ms": crate::ios_logs::wall_ms(),
        "stack": null, "stack_from": null,
        "error": format!("no stack: the main thread's stack needs root; a stall to {} s is also the system's ANR, with its stack", system_ms / 1000),
    })
}

/// What was found of an ANR's stack.
struct Found {
    stack: Option<String>,
    /// `trace` (a file in the ANR directory) or `dropbox`.
    from: Option<&'static str>,
    summary: Option<String>,
    dropbox: Option<Value>,
    error: Option<String>,
}

/// Looks for `a`'s stack until `timing.stack_wait` is up: first the newest trace file, then
/// DropBox's newest `*_anr` entry, neither of them used for an earlier ANR or present at the start. `None` when the watch was stopped.
fn find_stack(adb: &Adb, a: &LogAnr, timing: &Timing, used: &mut HashSet<(String, String)>, stopped: &Receiver<()>) -> Option<Found> {
    let deadline = Instant::now() + timing.stack_wait;
    let mut summary = None;
    let mut dropbox = None;
    loop {
        if let Some((name, stack)) = trace_stack(adb, a, &timing.anr_dir).filter(|(n, _)| !used.contains(&(n.clone(), "trace".into()))) {
            used.insert((name, "trace".into()));
            return Some(Found { stack: Some(stack), from: Some("trace"), summary, dropbox, error: None });
        }
        if let Ok((entries, _)) = crate::android_crash::entries(adb, Some(&a.package), DUMP) {
            let mine = entries
                .iter()
                .filter(|e| e.kind == Kind::Anr && (a.pid.is_none() || e.pid == a.pid) && !used.contains(&(e.time.clone(), e.tag.clone())))
                .max_by(|x, y| x.time.cmp(&y.time));
            if let Some(e) = mine {
                used.insert((e.time.clone(), e.tag.clone()));
                summary = e.summary.clone();
                dropbox = Some(json!({"tag": e.tag, "time": e.time}));
                let stack = anr::main_thread_stack(&e.text, e.pid.or(a.pid));
                let error = stack.is_none().then(|| "the DropBox entry has no main-thread dump".to_owned());
                let from = stack.is_some().then_some("dropbox");
                return Some(Found { stack, from, summary, dropbox, error });
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            let error = format!("no ANR trace or DropBox entry for it within {} s", timing.stack_wait.as_secs());
            return Some(Found { stack: None, from: None, summary, dropbox, error: Some(error) });
        }
        match stopped.recv_timeout(timing.stack_poll.min(left)) {
            Err(RecvTimeoutError::Timeout) => {}
            _ => return None,
        }
    }
}

/// The newest file of `dir` and its text; `None` when there is none or the shell can't read it.
fn newest_trace(adb: &Adb, dir: &str) -> Option<(String, String)> {
    let line = "f=$(ls -t \"$1\" 2>/dev/null | head -n 1); [ -n \"$f\" ] && echo \"$f\" && cat \"$1/$f\"";
    let args = ["-c", line, "sh", dir].map(str::to_owned);
    let ran = adb.exec("sh", &args, &[], DUMP).ok()?;
    let (name, text) = ran.stdout.split_once('\n')?;
    Some((name.to_owned(), text.to_owned()))
}

/// The newest trace's name and its main thread's stack, when it is a dump of `a`'s process.
fn trace_stack(adb: &Adb, a: &LogAnr, dir: &str) -> Option<(String, String)> {
    let (name, text) = newest_trace(adb, dir)?;
    // A trace of another process isn't this one's; one of an earlier ANR is told by its name.
    let pid = a.pid?;
    text.contains(&format!("----- pid {pid} at ")).then_some(())?;
    Some((name, anr::main_thread_stack(&text, Some(pid))?))
}

fn event(package: &str, a: &LogAnr, f: Found, system_ms: u64) -> Value {
    json!({
        "kind": "hang", "source": "anr", "pid": a.pid, "bundle_id": package, "threshold_ms": system_ms,
        "at_ms": crate::ios_logs::wall_ms(), "logcat_at": a.at, "component": a.component, "reason": a.reason,
        "summary": f.summary, "stack": f.stack, "stack_from": f.from, "dropbox": f.dropbox, "error": f.error,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::android_logs::tests::GuestRig;

    const SERIAL: &str = "emulator-5554";

    const ANR_LOG: &str = "\
12-13 10:00:05.123  1000  1100 E ActivityManager: ANR in com.example.app (com.example.app/.MainActivity)
12-13 10:00:05.123  1000  1100 E ActivityManager: PID: 4321
12-13 10:00:05.123  1000  1100 E ActivityManager: Reason: Input dispatching timed out (not responding)
";

    const THREADS: &str = "----- pid 4321 at 2026-12-13 10:00:05.300 -----\nCmd line: com.example.app\n\n\
\"main\" prio=5 tid=1 Sleeping\n  at java.lang.Thread.sleep(Native method)\n  at com.example.app.MainActivity.block(MainActivity.kt:42)\n\n\
\"Binder:4321_1\" prio=5 tid=12 Native\n  at libc.so\n";

    fn fast(dir: &std::path::Path) -> Timing {
        Timing {
            poll: Duration::from_millis(10),
            stack_wait: Duration::from_millis(300),
            stack_poll: Duration::from_millis(10),
            system_anr_ms: thread_stall::system_anr_ms("10\n"),
            anr_dir: dir.display().to_string(),
            stall_interval: None,
            proc_dir: "/nonexistent".into(),
            cgroup_dir: "/nonexistent".into(),
        }
    }

    fn dropbox_anr(rig: &GuestRig, pid: u32) {
        rig.guest_file(
            "dropbox.data_app_anr",
            &format!(
                "Drop box contents: 1 entries\n\n========================================\n2026-12-13 10:00:06 data_app_anr (text, 900 bytes)\n\
                 Process: com.example.app\nPID: {pid}\nSubject: Input dispatching timed out\n\n{THREADS}\n"
            ),
        );
    }

    /// Waits (up to 10 s) until `done` holds; a loaded host may run the watcher late.
    fn wait_until(done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn events(w: &Watches, device: &str, pid: i32, n: usize) -> Vec<Value> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let s = w.status(device, pid, 0).expect("status");
            let list = s["events"].as_array().cloned().unwrap_or_default();
            if list.len() >= n || Instant::now() > deadline {
                return list;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn an_anr_after_the_start_is_one_hang_event_with_the_main_thread_stack_from_dropbox() {
        let rig = GuestRig::new("hang-dropbox");
        let nothing = rig.root_dir().join("no-anr-dir");
        // An ANR from before the watch isn't an event.
        rig.guest_file("logcat.txt", &ANR_LOG.replace("10:00:05", "09:00:05"));
        let w = Watches::default();
        start(&w, "d", rig.adb(SERIAL), "com.example.app", 4321, None, fast(&nothing)).expect("start");
        std::thread::sleep(Duration::from_millis(60));
        assert!(w.status("d", 4321, 0).expect("status")["events"].as_array().is_some_and(Vec::is_empty));
        // The system's ANR, then the entry that follows.
        dropbox_anr(&rig, 4321);
        let both = format!("{}{ANR_LOG}", ANR_LOG.replace("10:00:05", "09:00:05"));
        rig.guest_file("logcat.txt", &both);
        let got = events(&w, "d", 4321, 1);
        assert_eq!(got.len(), 1, "{got:?}");
        let ev = &got[0];
        assert_eq!(
            (ev["kind"].as_str(), ev["pid"].as_i64(), ev["bundle_id"].as_str()),
            (Some("hang"), Some(4321), Some("com.example.app"))
        );
        assert_eq!((ev["stack_from"].as_str(), ev["seq"].as_u64()), (Some("dropbox"), Some(1)));
        assert!(ev["stack"].as_str().is_some_and(|s| s.contains("MainActivity.block") && !s.contains("Binder")), "{ev}");
        assert_eq!(ev["reason"].as_str(), Some("Input dispatching timed out (not responding)"));
        assert_eq!(ev["component"].as_str(), Some("com.example.app/.MainActivity"));
        assert_eq!(ev["dropbox"]["tag"].as_str(), Some("data_app_anr"));
        assert_eq!(ev["threshold_ms"].as_u64(), Some(50_000), "this guest's timeouts are stretched ten times");
        // Read again, the same line is not a second event.
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(w.status("d", 4321, 0).expect("status")["events"].as_array().map(Vec::len), Some(1));
        assert_eq!(w.stop("d", 4321).expect("stop")["events"].as_array().map(Vec::len), Some(1));
    }

    #[test]
    fn a_trace_in_the_anr_directory_is_read_before_dropbox() {
        let rig = GuestRig::new("hang-trace");
        let dir = rig.root_dir().join("anr");
        std::fs::create_dir_all(&dir).expect("dir");
        rig.guest_file("logcat.txt", "");
        let w = Watches::default();
        start(&w, "d", rig.adb(SERIAL), "com.example.app", 4321, None, fast(&dir)).expect("start");
        let after_start = rig.guest_calls().len();
        // The trace ART writes for this ANR (one already there at the start is an earlier one's).
        std::fs::write(dir.join("anr_2026-12-13-10-00-05-300"), THREADS.replace("MainActivity.block", "FromTrace.run")).expect("trace");
        rig.guest_file("logcat.txt", ANR_LOG);
        let got = events(&w, "d", 4321, 1);
        assert_eq!(got[0]["stack_from"].as_str(), Some("trace"), "{got:?}");
        assert!(got[0]["stack"].as_str().is_some_and(|s| s.contains("FromTrace.run")), "{got:?}");
        assert!(
            !rig.guest_calls()[after_start..].iter().any(|c| c.starts_with("dumpsys ")),
            "a trace needs no DropBox read: {:?}",
            rig.guest_calls()
        );
        w.stop("d", 4321).expect("stop");
    }

    #[test]
    fn an_anr_with_no_stack_to_find_is_an_event_that_says_so() {
        let rig = GuestRig::new("hang-none");
        rig.guest_file("logcat.txt", "");
        let w = Watches::default();
        start(&w, "d", rig.adb(SERIAL), "com.example.app", 4321, None, fast(&rig.root_dir().join("none"))).expect("start");
        rig.guest_file("logcat.txt", ANR_LOG);
        let got = events(&w, "d", 4321, 1);
        assert!(got[0]["stack"].is_null(), "{got:?}");
        assert!(got[0]["error"].as_str().is_some_and(|e| e.starts_with("no ANR trace or DropBox entry")), "{got:?}");
        w.stop("d", 4321).expect("stop");
    }

    #[test]
    fn another_apps_anr_and_a_responsive_app_make_no_event_and_cost_one_logcat_read_a_poll() {
        let rig = GuestRig::new("hang-other");
        rig.guest_file("logcat.txt", "");
        let w = Watches::default();
        start(&w, "d", rig.adb(SERIAL), "com.example.app", 4321, None, fast(&rig.root_dir().join("none"))).expect("start");
        let before = rig.guest_calls().len();
        rig.guest_file("logcat.txt", &ANR_LOG.replace("com.example.app", "com.other"));
        // Wait for two polls after the write (the first may have started before it), never a fixed
        // sleep: a loaded host can run no poll in 100 ms.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let logcat_polls = || rig.guest_calls()[before..].iter().filter(|c| c.starts_with("logcat ")).count();
        while logcat_polls() < 2 {
            assert!(std::time::Instant::now() < deadline, "no logcat poll in 10 s: {:?}", rig.guest_calls());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(w.status("d", 4321, 0).expect("status")["events"].as_array().map(Vec::len), Some(0));
        let calls = rig.guest_calls().split_off(before);
        // Adb::exec's start-time probe may run `ps` on a host without /proc; nothing else runs.
        let guest: Vec<&String> = calls.iter().filter(|c| !c.starts_with("ps ")).collect();
        assert!(guest.iter().all(|c| c.starts_with("logcat ")), "only logcat while nothing hangs: {calls:?}");
        assert!(guest[0].starts_with("logcat -d -v threadtime ActivityManager:E"), "{calls:?}");
        w.stop("d", 4321).expect("stop");
    }

    #[test]
    fn an_older_anr_of_the_same_pid_is_not_the_stack_of_a_later_one() {
        let rig = GuestRig::new("hang-older");
        // The app ANRed before the watch, was told to wait, and ANRs again under the same pid.
        let old = THREADS.replace("MainActivity.block", "OldStall.run");
        let entry = |time: &str, threads: &str| {
            format!(
                "========================================\n{time} data_app_anr (text, 900 bytes)\nProcess: com.example.app\nPID: 4321\n\
                 Subject: Input dispatching timed out\n\n{threads}\n"
            )
        };
        rig.guest_file("dropbox.data_app_anr", &format!("Drop box contents: 1 entries\n\n{}", entry("2026-12-13 09:00:06", &old)));
        rig.guest_file("logcat.txt", "");
        let w = Watches::default();
        // A busy machine may take long to file the new entry.
        let timing = Timing { stack_wait: Duration::from_secs(30), ..fast(&rig.root_dir().join("none")) };
        start(&w, "d", rig.adb(SERIAL), "com.example.app", 4321, None, timing).expect("start");
        // ActivityManager logs the ANR before DropBox files it: the old entry is all there is for a while.
        rig.guest_file("logcat.txt", ANR_LOG);
        std::thread::sleep(Duration::from_millis(100));
        assert!(w.status("d", 4321, 0).expect("status")["events"].as_array().is_some_and(Vec::is_empty), "waiting for the new entry");
        // Then the new entry is filed (the listing is unordered across tags and entries).
        let new = entry("2026-12-13 10:00:06", &THREADS.replace("MainActivity.block", "NewStall.run"));
        rig.guest_file("dropbox.data_app_anr", &format!("Drop box contents: 2 entries\n\n{new}{}", entry("2026-12-13 09:00:06", &old)));
        let got = events(&w, "d", 4321, 1);
        assert!(got[0]["stack"].as_str().is_some_and(|s| s.contains("NewStall.run") && !s.contains("OldStall")), "{got:?}");
        w.stop("d", 4321).expect("stop");
    }

    #[test]
    fn a_second_watch_of_one_pid_is_refused() {
        let rig = GuestRig::new("hang-twice");
        rig.guest_file("logcat.txt", "");
        let w = Watches::default();
        start(&w, "d", rig.adb(SERIAL), "com.example.app", 4321, None, fast(&rig.root_dir().join("none"))).expect("start");
        let err = start(&w, "d", rig.adb(SERIAL), "com.example.app", 4321, None, fast(&rig.root_dir().join("none")));
        assert!(err.is_err_and(|e| e.contains("already watched")));
        w.stop("d", 4321).expect("stop");
    }

    const STAT: &str = "4321 (com.example.app) S 310 310 0 0 -1 0 0 0 0 0 1 1 0 0 20 0 28 0 5000 1 2 3\n";

    /// A fake `/proc/4321/task/4321` in the guest's directory, as `stat`, `schedstat` and `wchan` read.
    fn proc_thread(rig: &GuestRig, state: char, run_ns: u64, slices: u64, wchan: &str) -> String {
        let dir = rig.root_dir().join("proc/4321/task/4321");
        std::fs::create_dir_all(&dir).expect("proc dir");
        // Written beside and renamed over, so a poll never reads a file emptied mid-write.
        let put = |path: std::path::PathBuf, text: String| {
            let tmp = path.with_extension("tmp");
            std::fs::write(&tmp, text).expect("write");
            std::fs::rename(tmp, path).expect("rename");
        };
        put(dir.join("stat"), STAT.replacen(") S ", &format!(") {state} "), 1));
        put(dir.join("schedstat"), format!("{run_ns} 0 {slices}\n"));
        put(dir.join("wchan"), wchan.to_owned());
        put(rig.root_dir().join("proc/4321/cgroup"), "0::/uid_10123/pid_4321\n".to_owned());
        rig.root_dir().join("proc").display().to_string()
    }

    fn stalling(proc_dir: String) -> Timing {
        let cgroup_dir = proc_dir.replace("proc", "cgroup");
        Timing { stall_interval: Some(Duration::from_millis(10)), proc_dir, cgroup_dir, ..fast(std::path::Path::new("/nonexistent")) }
    }

    #[test]
    fn a_main_thread_blocked_past_the_threshold_is_one_stall_event_without_a_stack() {
        let rig = GuestRig::new("hang-stall");
        rig.guest_file("logcat.txt", "");
        let proc_dir = proc_thread(&rig, 'S', 5_000_000, 40, "do_epoll_wait\n");
        let w = Watches::default();
        start(&w, "d", rig.adb(SERIAL), "com.example.app", 4321, Some(150), stalling(proc_dir.clone())).expect("start");
        // An idle looper is waiting in epoll: no event however long.
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(w.status("d", 4321, 0).expect("status")["events"].as_array().map(Vec::len), Some(0));
        // The main thread now sleeps on a lock and gets no timeslice.
        proc_thread(&rig, 'S', 5_000_000, 40, "futex_wait_queue_me\n");
        let got = events(&w, "d", 4321, 1);
        assert_eq!(got.len(), 1, "{got:?}");
        let ev = &got[0];
        assert_eq!((ev["kind"].as_str(), ev["source"].as_str(), ev["stall_kind"].as_str()), (Some("hang"), Some("stall"), Some("blocked")));
        assert_eq!((ev["pid"].as_i64(), ev["threshold_ms"].as_u64()), (Some(4321), Some(150)));
        assert!(ev["stalled_ms"].as_u64().is_some_and(|ms| ms >= 150), "{ev}");
        assert!(ev["stack"].is_null() && ev["error"].as_str().is_some_and(|e| e.starts_with("no stack")), "{ev}");
        // The same stall isn't a second event; the thread running again and stalling is.
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(w.status("d", 4321, 0).expect("status")["events"].as_array().map(Vec::len), Some(1));
        proc_thread(&rig, 'S', 9_000_000, 45, "do_epoll_wait\n");
        std::thread::sleep(Duration::from_millis(60));
        proc_thread(&rig, 'D', 9_000_000, 45, "io_schedule\n");
        assert_eq!(events(&w, "d", 4321, 2).len(), 2);
        w.stop("d", 4321).expect("stop");
    }

    #[test]
    fn a_responsive_app_costs_one_shell_read_a_poll_and_an_exited_app_ends_the_reading() {
        let rig = GuestRig::new("hang-stall-cost");
        rig.guest_file("logcat.txt", "");
        let proc_dir = proc_thread(&rig, 'S', 5_000_000, 40, "do_epoll_wait\n");
        let w = Watches::default();
        start(&w, "d", rig.adb(SERIAL), "com.example.app", 4321, Some(150), stalling(proc_dir)).expect("start");
        let before = rig.adb_calls().len();
        wait_until(|| rig.adb_calls()[before..].iter().any(|c| c.contains("==stat")));
        let calls = rig.adb_calls().split_off(before);
        assert!(!calls.is_empty() && calls.iter().any(|c| c.contains("==stat")), "{calls:?}");
        // The proc files go with the app: no event, and no more reads of them.
        std::fs::remove_dir_all(rig.root_dir().join("proc")).expect("exit");
        let reads = || rig.adb_calls().iter().filter(|c| c.contains("==stat")).count();
        // The reads stop once the watcher sees the thread gone: wait until none lands for a while.
        let mut n = reads();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            std::thread::sleep(Duration::from_millis(100));
            let now = reads();
            if now == n || Instant::now() > deadline {
                break;
            }
            n = now;
        }
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(reads(), n, "no more reads of the gone thread");
        assert_eq!(w.status("d", 4321, 0).expect("status")["events"].as_array().map(Vec::len), Some(0));
        w.stop("d", 4321).expect("stop");
    }

    #[test]
    fn a_frozen_app_makes_no_stall_event_and_a_thawed_one_does() {
        let rig = GuestRig::new("hang-frozen");
        rig.guest_file("logcat.txt", "");
        // The freezer reports a frozen task as D, with no run time.
        let proc_dir = proc_thread(&rig, 'D', 5_000_000, 40, "0\n");
        let cg = rig.root_dir().join("cgroup/uid_10123/pid_4321");
        std::fs::create_dir_all(&cg).expect("cgroup");
        std::fs::write(cg.join("cgroup.freeze"), "1\n").expect("freeze");
        let w = Watches::default();
        start(&w, "d", rig.adb(SERIAL), "com.example.app", 4321, Some(100), stalling(proc_dir)).expect("start");
        let reads = || rig.adb_calls().iter().filter(|c| c.contains("==stat")).count();
        wait_until(|| reads() >= 30);
        assert_eq!(w.status("d", 4321, 0).expect("status")["events"].as_array().map(Vec::len), Some(0));
        std::fs::write(cg.join("cgroup.freeze"), "0\n").expect("thaw");
        assert_eq!(events(&w, "d", 4321, 1).len(), 1, "the same D thread, thawed, is a stall");
        w.stop("d", 4321).expect("stop");
    }
}
