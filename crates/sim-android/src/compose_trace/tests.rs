use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::*;
use crate::apps::Deadlines;
use crate::testing::{FAKE_COMPOSE_ADB, write_script};

/// The compose-trace fake adb ([`FAKE_COMPOSE_ADB`]) for one test, in a directory of its own.
struct Rig {
    dir: PathBuf,
}

impl Rig {
    fn new(tag: &str) -> Rig {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = PathBuf::from("/tmp").join(format!("sa-ct-{tag}-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("rig dir");
        write_script(&dir.join("adb"), FAKE_COMPOSE_ADB);
        let rig = Rig { dir };
        rig.set("debuggable", "1\n");
        rig.set("sdk", "36\n");
        rig.set("dumpsys", "    flags=[ HAS_CODE ALLOW_CLEAR_USER_DATA ]\n");
        rig
    }

    fn set(&self, name: &str, text: &str) {
        std::fs::write(self.dir.join(name), text).expect("answer");
    }

    /// A recorded capture from `sim-trace/testdata/compose-trace` as the answer `name`, and its pid.
    fn fixture(&self, name: &str, fixture: &str) {
        let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sim-trace/testdata/compose-trace").join(fixture);
        std::fs::copy(&from, self.dir.join(name)).unwrap_or_else(|e| panic!("{}: {e}", from.display()));
    }

    fn adb(&self) -> Adb {
        Adb {
            adb: self.dir.join("adb"),
            serial: "emulator-5710".into(),
            bundletool: None,
            pid_wait: Duration::ZERO,
            deadlines: Deadlines::default(),
            native: None,
        }
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("adb.log"))
            .unwrap_or_default()
            .lines()
            .map(|l| l.replacen("-s emulator-5710 ", "", 1))
            .collect()
    }

    fn measure_in(&self, package: &str, tracing_root: &Path) -> Result<Captured, String> {
        self.adb().compose_trace(&Request {
            package,
            duration: Duration::from_secs(4),
            top: 5,
            tracing_lib: None,
            tracing_root: Some(tracing_root),
        })
    }

    fn measure(&self, package: &str, seconds: u64, tracing_lib: Option<&Path>) -> Result<Captured, String> {
        self.adb().compose_trace(&Request { package, duration: Duration::from_secs(seconds), top: 5, tracing_lib, tracing_root: None })
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const PLAIN: &str = "dev.simee.composesample.plain";
/// The frames the views app of the no-Compose fixture drew.
const VIEWS_FRAMES: u32 = 3;
const LEGACY: &str = "dev.simee.composesample.legacy";
const TRACED: &str = "dev.simee.composesample.traced";

#[test]
fn an_app_that_isnt_running_or_a_bad_name_is_refused_before_anything_is_captured() {
    let rig = Rig::new("stopped");
    assert_eq!(rig.measure(PLAIN, 5, None).expect_err("stopped"), format!("{PLAIN} isn't running: launch it, then measure"));
    assert!(rig.measure("x; reboot", 5, None).is_err());
    assert_eq!(rig.calls(), [format!("shell pidof -s {PLAIN}")]);
}

#[test]
fn a_release_app_without_runtime_tracing_gives_passes_and_frames_and_says_why_no_names() {
    let rig = Rig::new("plain");
    rig.set("pid", "14293\n");
    rig.fixture("trace", "sections-release-compose-1.13-api36.pftrace");
    let got = rig.measure(PLAIN, 4, None).expect("measured");
    let s = &got.summary;
    assert_eq!((got.pid, s.passes, s.updates, s.named, s.exact), (14293, 8, 8, false, true));
    assert!(s.frames == 8 && s.update_ms > 0.0 && s.nodes.is_empty(), "{s:?}");
    assert_eq!(s.per_frame.len(), 8);
    assert!(s.limits.iter().any(|l| l.contains("doesn't bundle androidx.compose.runtime:runtime-tracing")), "{:?}", s.limits);
    assert!(got.in_process.is_none() && !got.trace.is_empty());
    let calls = rig.calls();
    let perfetto = calls.iter().find(|c| c.starts_with("exec-out")).expect("perfetto ran");
    assert!(
        perfetto.contains(&format!("atrace_apps: \"{PLAIN}\""))
            && perfetto.contains("duration_ms: 4000")
            && !perfetto.contains("track_event"),
        "{perfetto}"
    );
    assert!(perfetto.contains("| perfetto -c - --txt -o - 2>/data/local/tmp/simee-compose-trace-"), "{perfetto}");
    // Both tracers were asked for, in order, and nothing was pushed or pulled.
    let asked: Vec<&String> = calls.iter().filter(|c| c.contains("am broadcast")).collect();
    assert_eq!(asked.len(), 2, "{calls:?}");
    assert!(asked[0].contains(
        "androidx.tracing.profiler.action.START -n dev.simee.composesample.plain/androidx.tracing.profiler.ConnectedProfilerTracingReceiver"
    ));
    assert!(asked[1].contains(
        "androidx.tracing.perfetto.action.ENABLE_TRACING -n dev.simee.composesample.plain/androidx.tracing.perfetto.TracingReceiver"
    ));
    assert!(!calls.iter().any(|c| c.starts_with("push") || c.starts_with("exec-out tail")));
}

#[test]
fn the_window_opens_when_perfetto_starts_not_before_the_tracers_are_asked() {
    let rig = Rig::new("started");
    rig.set("pid", "14293\n");
    rig.set("slow", "0.2\n");
    rig.fixture("trace", "sections-release-compose-1.13-api36.pftrace");
    let called = wall_ms();
    let got = rig.measure(PLAIN, 4, None).expect("measured");
    let returned = wall_ms();
    // Two broadcasts of 200 ms each come before perfetto: the window starts after them.
    assert!(got.started_ms >= called + 400 && got.started_ms <= returned, "{called} {} {returned}", got.started_ms);
}

#[test]
fn the_perfetto_sdk_tracer_names_composables_in_the_capture_itself() {
    let rig = Rig::new("sdk");
    rig.set("pid", "14347\n");
    rig.set("ENABLE_TRACING", "Broadcast completed: result=1, data=\"{\"exitCode\":1,\"requiredVersion\":\"1.0.1\"}\"\n");
    rig.fixture("trace", "sdk-names-release-compose-1.12-api36.pftrace");
    let got = rig.measure(LEGACY, 4, None).expect("measured");
    let s = &got.summary;
    assert!(s.named && s.passes == 8, "{s:?}");
    let counter = s.nodes.iter().find(|n| n.name == "dev.simee.composesample.CounterText").expect("the app's composable");
    assert_eq!((counter.file.as_str(), counter.line, counter.updates), ("MainActivity.kt", 94, 8));
    assert!(counter.total_ms > 0.0 && counter.causes.is_empty());
    assert!(s.truncated > 0 && s.nodes.len() == 5);
    assert!(!s.limits.iter().any(|l| l.contains("per-composable")), "{:?}", s.limits);
    let calls = rig.calls();
    let perfetto = calls.iter().find(|c| c.starts_with("exec-out")).expect("perfetto ran");
    assert!(perfetto.contains("name: \"track_event\"") && perfetto.contains(&format!("producer_name_filter: \"{LEGACY}\"")), "{perfetto}");
}

#[test]
fn a_missing_native_library_is_pushed_when_given_and_explained_when_not() {
    let missing = "Broadcast completed: result=11, data=\"{\"exitCode\":11,\"requiredVersion\":\"1.0.1\",\"message\":\"java.lang.UnsatisfiedLinkError: dlopen failed\"}\"\n";
    let rig = Rig::new("nobin");
    rig.set("pid", "14347\n");
    rig.set("ENABLE_TRACING", missing);
    rig.fixture("trace", "sections-release-compose-1.13-api36.pftrace");
    let got = rig.measure(LEGACY, 4, None).expect("measured");
    let limit = got.summary.limits.iter().find(|l| l.contains("per-composable")).expect("a limit");
    assert!(
        limit.contains("without its native library")
            && limit.contains("libtracing_perfetto.so 1.0.1")
            && limit.contains("SIMEE_TRACING_PERFETTO"),
        "{limit}"
    );
    assert!(!rig.calls().iter().any(|c| c.starts_with("push")));

    // A directory laid out like the AAR's jni/: the device's ABI picks the file.
    let lib = rig.dir.join("jni/arm64-v8a");
    std::fs::create_dir_all(&lib).expect("lib dir");
    std::fs::write(lib.join("libtracing_perfetto.so"), b"\x7fELF").expect("lib");
    let got = rig.measure(LEGACY, 4, Some(&rig.dir.join("jni"))).expect("measured");
    let calls = rig.calls();
    let target = format!("/sdcard/Android/media/{LEGACY}/libtracing_perfetto.so");
    assert!(calls.iter().any(|c| c.starts_with("push ") && c.ends_with(&target)), "{calls:?}");
    assert!(calls.iter().any(|c| c.contains(&format!("ENABLE_TRACING --es path '{target}' -n {LEGACY}/"))), "{calls:?}");
    // The fake still answers "missing": the push was not accepted, and the limit says so.
    assert!(got.summary.limits.iter().any(|l| l.contains("wasn't accepted")), "{:?}", got.summary.limits);

    // A path that isn't there, and a push that fails.
    let got = rig.measure(LEGACY, 4, Some(Path::new("/nonexistent/libtracing_perfetto.so"))).expect("measured");
    assert!(got.summary.limits.iter().any(|l| l.contains("/nonexistent/libtracing_perfetto.so isn't a file")), "{:?}", got.summary.limits);
    rig.set("push-fails", "");
    let got = rig.measure(LEGACY, 4, Some(&lib.join("libtracing_perfetto.so"))).expect("measured");
    assert!(got.summary.limits.iter().any(|l| l.contains("pushing it failed: adb: error: failed to copy")), "{:?}", got.summary.limits);
}

/// The library `emu -provision-tracing` fetched is the one pushed, picked by the version the app
/// asks for and the device's ABI; an unfetched version, and a version that isn't one, push nothing.
#[test]
fn a_fetched_native_library_is_pushed_by_the_version_the_app_asks_for() {
    let rig = Rig::new("fetched");
    rig.set("pid", "14347\n");
    rig.set("ENABLE_TRACING", "Broadcast completed: result=11, data=\"{\"exitCode\":11,\"requiredVersion\":\"1.0.1\"}\"\n");
    rig.fixture("trace", "sections-release-compose-1.13-api36.pftrace");
    let root = rig.dir.join("tracing-perfetto");
    std::fs::create_dir_all(root.join("1.0.1/arm64-v8a")).expect("dir");
    std::fs::write(root.join("1.0.1/arm64-v8a/libtracing_perfetto.so"), b"\x7fELF").expect("lib");

    let got = rig.measure_in(LEGACY, &root).expect("measured");
    let calls = rig.calls();
    assert!(calls.iter().any(|c| c.starts_with("push ") && c.contains("1.0.1/arm64-v8a/libtracing_perfetto.so")), "{calls:?}");
    assert!(got.summary.limits.iter().any(|l| l.contains("wasn't accepted")), "{:?}", got.summary.limits);

    // Another version was asked for: nothing fetched, and the limit says how to fetch it.
    std::fs::remove_dir_all(root.join("1.0.1")).expect("rm");
    let got = rig.measure_in(LEGACY, &root).expect("measured");
    let limit = got.summary.limits.iter().find(|l| l.contains("per-composable")).expect("a limit");
    assert!(limit.contains("none was fetched") && limit.contains("emu -provision-tracing 1.0.1"), "{limit}");

    // The version is the app's word: one that climbs out of the directory is not looked up.
    assert!(!super::is_version("../../x") && !super::is_version("") && super::is_version("1.0.0-rc01"));
}

#[test]
fn the_apps_own_trace_names_composables_and_their_causes_and_is_stopped_and_removed() {
    let rig = Rig::new("wire");
    let dir = format!("/sdcard/Android/media/{TRACED}/perfetto_traces");
    let flushed = format!("Broadcast completed: result=2, data=\"/storage/emulated/0/Android/media/{TRACED}/perfetto_traces\"\n");
    rig.set("pid", "4473\n");
    rig.set("START", "Broadcast completed: result=1\n");
    rig.set("START_RECOMPOSE_TRACING", "Broadcast completed: result=1\n");
    rig.set("FLUSH_TRACES_GET_PATH", &flushed);
    // The app's trace file held 5000 bytes from an earlier window, and an older process's file is whole.
    rig.set("stat-1", &format!("{dir}/perfetto-2026-11-28-21-52-33-0.perfetto-trace 5000\n"));
    rig.set("stat-2", &format!("{dir}/perfetto-2026-11-28-21-52-33-0.perfetto-trace 81000\n{dir}/perfetto-2026-11-28-22-00-00-0.perfetto-trace 700\n{dir}/$(reboot).perfetto-trace 9\n"));
    rig.fixture("trace", "sections-own-tail-release-compose-1.13-api36.pftrace");
    rig.fixture("in-process", "in-process-tail-release-compose-1.13-api36.perfetto-trace");
    let got = rig.measure(TRACED, 4, None).expect("measured");
    let s = &got.summary;
    assert!(s.named && s.passes == 8 && got.in_process.is_some(), "{s:?}");
    let screen = s.nodes.iter().find(|n| n.name == "dev.simee.composesample.Screen").expect("the app's composable");
    assert_eq!(screen.updates, 8);
    assert_eq!(screen.causes, ["MutableIntState written"]);
    let calls = rig.calls();
    let order: Vec<usize> = [
        "action.START -n",
        "START_RECOMPOSE_TRACING",
        "FLUSH_TRACES_GET_PATH",
        "shell stat -c",
        "exec-out echo",
        "exec-out tail -c",
        "action.STOP -n",
        "STOP_RECOMPOSE_TRACING",
    ]
    .iter()
    .map(|what| calls.iter().position(|c| c.contains(what)).unwrap_or_else(|| panic!("no {what} in {calls:?}")))
    .collect();
    assert!(order.is_sorted(), "{calls:?}");
    assert_eq!(calls.iter().filter(|c| c.contains("FLUSH_TRACES_GET_PATH")).count(), 2, "before the window and after");
    // Only what the window added is read: the first file past its 5000 bytes, the new one whole;
    // a name that would run in the shell is left alone.
    let read = calls.iter().find(|c| c.starts_with("exec-out tail")).expect("read");
    assert_eq!(
        *read,
        format!(
            "exec-out tail -c +5001 {dir}/perfetto-2026-11-28-21-52-33-0.perfetto-trace; tail -c +1 {dir}/perfetto-2026-11-28-22-00-00-0.perfetto-trace; echo; echo simee-end"
        )
    );
    assert_eq!(
        calls.iter().filter(|c| **c == format!("shell rm -rf {dir}")).count(),
        3,
        "before the start, after the first flush and at the end: {calls:?}"
    );
    // The Perfetto SDK tracer isn't asked for once the app's own answered.
    assert!(!calls.iter().any(|c| c.contains("ENABLE_TRACING")) && !calls.iter().any(|c| c.contains("track_event")));
}

#[test]
fn an_own_trace_that_cant_be_read_costs_the_names_not_the_measurement() {
    let rig = Rig::new("wire-fail");
    rig.set("pid", "4473\n");
    rig.set("START", "Broadcast completed: result=1\n");
    rig.fixture("trace", "sections-own-tail-release-compose-1.13-api36.pftrace");
    let limit = |got: &Captured| got.summary.limits.iter().find(|l| l.starts_with("no per-composable names")).cloned().unwrap_or_default();
    // The flush isn't answered (result=0).
    let got = rig.measure(TRACED, 4, None).expect("measured");
    assert!(!got.summary.named && got.summary.passes == 8);
    assert_eq!(limit(&got), "no per-composable names: the app's tracer answered 0 to the flush request");
    assert!(rig.calls().iter().any(|c| c.contains("action.STOP -n")), "stopped all the same");
    // Flushed, and no file there.
    rig.set("FLUSH_TRACES_GET_PATH", "Broadcast completed: result=2, data=\"/x\"\n");
    let got = rig.measure(TRACED, 4, None).expect("measured");
    assert_eq!(limit(&got), "no per-composable names: the app's tracer flushed no trace");
    // A file that gained nothing in the window (stat calls 4 and 5: this measurement's two).
    rig.set("stat-4", "/d/a.perfetto-trace 40\n");
    rig.set("stat-5", "/d/a.perfetto-trace 40\n");
    let got = rig.measure(TRACED, 4, None).expect("measured");
    assert_eq!(limit(&got), "no per-composable names: the app's tracer wrote nothing in the window");
    assert!(rig.calls().iter().any(|c| c.contains("tail -c +41 ")));
    // A tracer that only starts with the app.
    rig.set("START", "Broadcast completed: result=-2\n");
    let got = rig.measure(TRACED, 4, None).expect("measured");
    assert!(limit(&got).contains("answered -2 to the start request") && limit(&got).contains("relaunch"), "{}", limit(&got));
}

#[test]
fn sizes_parse_and_a_file_that_shrank_is_read_whole() {
    assert_eq!(
        parse_sizes("/a/b/x-1.perfetto-trace 12\n  /a/b/y.perfetto-trace 0\nstat: no such file\n/a/b/z z.perfetto-trace 5\n/a/b/q 1x\n"),
        [("x-1.perfetto-trace".to_owned(), 12), ("y.perfetto-trace".to_owned(), 0)]
    );
    let rig = Rig::new("shrank");
    rig.set("pid", "4473\n");
    rig.set("START", "Broadcast completed: result=1\n");
    rig.set("FLUSH_TRACES_GET_PATH", "Broadcast completed: result=2, data=\"/x\"\n");
    rig.set("stat-1", "/d/a.perfetto-trace 900\n");
    rig.set("stat-2", "/d/a.perfetto-trace 300\n");
    rig.fixture("trace", "sections-own-tail-release-compose-1.13-api36.pftrace");
    rig.fixture("in-process", "in-process-tail-release-compose-1.13-api36.perfetto-trace");
    assert!(rig.measure(TRACED, 4, None).expect("measured").summary.named);
    assert!(rig.calls().iter().any(|c| c.contains("tail -c +1 ")));
}

#[test]
fn frames_without_compose_sections_measure_as_zero_with_what_that_can_mean() {
    // The launcher on an API 36 image, swiped: drawn with views.
    let rig = Rig::new("views");
    rig.set("pid", "1048\n");
    rig.set("debuggable", "0\n");
    rig.fixture("trace", "no-compose-sections-launcher-api36.pftrace");
    let limit = |rig: &Rig| {
        let got = rig.measure("com.google.android.apps.nexuslauncher", 2, None).expect("measured");
        assert_eq!((got.summary.passes, got.summary.updates, got.summary.frames), (0, 0, VIEWS_FRAMES));
        got.summary.limits.iter().find(|l| l.starts_with("the app drew")).cloned().unwrap_or_default()
    };
    let plain = format!(
        "the app drew {VIEWS_FRAMES} frames and wrote no Compose trace section: it doesn't draw with Compose, or nothing in its Compose UI changed in the window"
    );
    assert_eq!(limit(&rig), plain);
    // The same capture on a user image older than Android 12, where a release build's sections are dropped.
    rig.set("sdk", "30\n");
    let old = limit(&rig);
    assert!(
        old.starts_with(&plain)
            && old.contains("user image (older than Android 12) drops")
            && old.contains("<profileable android:shell=\"true\"/>"),
        "{old}"
    );
    // A userdebug image of that age records every app's.
    rig.set("debuggable", "1\n");
    assert_eq!(limit(&rig), plain);
}

#[test]
fn a_perfetto_that_writes_nothing_fails_with_what_it_said() {
    let rig = Rig::new("broken");
    rig.set("pid", "14293\n");
    rig.set("perfetto.log", "[001.2] perfetto_cmd.cc:1 Connecting\n[001.3] perfetto_cmd.cc:9 Could not parse TraceConfig proto\n\n");
    assert_eq!(
        rig.measure(PLAIN, 4, None).expect_err("no trace"),
        "perfetto wrote no trace: [001.3] perfetto_cmd.cc:9 Could not parse TraceConfig proto"
    );
    rig.set("trace", "this is not a trace");
    assert!(rig.measure(PLAIN, 4, None).expect_err("not a trace").starts_with("perfetto's output: not a Perfetto trace"));
}

/// #5894: `exec-out` exits 0 when adb loses the device halfway, so a trace without its end mark is an error.
#[test]
fn a_trace_that_adb_cut_short_is_an_error_and_an_own_one_costs_only_the_names() {
    let rig = Rig::new("cut");
    rig.set("pid", "4473\n");
    rig.set("START", "Broadcast completed: result=1\n");
    rig.set("FLUSH_TRACES_GET_PATH", "Broadcast completed: result=2, data=\"/x\"\n");
    rig.set("stat-1", "/d/a.perfetto-trace 900\n");
    rig.set("stat-2", "/d/a.perfetto-trace 300\n");
    rig.fixture("trace", "sections-own-tail-release-compose-1.13-api36.pftrace");
    rig.fixture("in-process", "in-process-tail-release-compose-1.13-api36.perfetto-trace");
    rig.set("cut-own", "");
    let got = rig.measure(TRACED, 4, None).expect("measured");
    assert!(!got.summary.named && got.summary.limits.iter().any(|l| l.contains("adb lost its connection")), "{:?}", got.summary.limits);
    rig.set("cut", "");
    let e = rig.measure(TRACED, 4, None).expect_err("cut");
    assert!(e.contains("ended early") && e.contains("adb lost its connection"), "{e}");
}

#[test]
fn an_idle_app_measures_as_zero_and_says_so() {
    let rig = Rig::new("idle");
    rig.set("pid", "424242\n");
    rig.fixture("trace", "sections-release-compose-1.13-api36.pftrace");
    let got = rig.measure(PLAIN, 4, None).expect("measured");
    assert_eq!((got.summary.frames, got.summary.passes, got.summary.updates), (0, 0, 0));
    assert!(
        got.summary.limits.iter().any(|l| l == "the app drew no frame in the window: nothing says whether it draws with Compose"),
        "{:?}",
        got.summary.limits
    );
}
