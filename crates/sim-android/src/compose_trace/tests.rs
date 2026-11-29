use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::*;
use crate::apps::Deadlines;
use crate::testing::write_script;

/// A fake adb for one test, in a directory of its own. It answers `pidof`, the `getprop`s,
/// `dumpsys package`, each `am broadcast` from the file named for its action's last word
/// (`START`, `ENABLE_TRACING`, ...; "result=0", as from a missing receiver, without one),
/// `exec-out ... perfetto` with the file `trace`, `exec-out tail` with `in-process`, and the
/// n-th `stat` with the file `stat-<n>`.
struct Rig {
    dir: PathBuf,
}

const FAKE: &str = r#"d="$(dirname "$0")"
echo "$*" >> "$d/adb.log"
[ "$1" = "-s" ] && shift 2
answer() { if [ -e "$d/$1" ]; then cat "$d/$1"; else echo "Broadcast completed: result=0"; fi; }
case "$1 $2" in
  "shell pidof -s "*) [ -e "$d/pid" ] && cat "$d/pid" || exit 1;;
  "shell getprop ro.debuggable") cat "$d/debuggable";;
  "shell getprop ro.build.version.sdk") cat "$d/sdk";;
  "shell getprop ro.product.cpu.abi") echo arm64-v8a;;
  "shell dumpsys package "*) cat "$d/dumpsys";;
  "shell am broadcast -a "*) a=${2#shell am broadcast -a }; a=${2#am broadcast -a }; a=${a%% *}; answer "${a##*.}";;
  "exec-out echo "*perfetto*) [ -e "$d/trace" ] && cat "$d/trace";;
  "exec-out tail -c "*) [ -e "$d/in-process" ] && cat "$d/in-process";;
  "shell stat -c "*) echo x >> "$d/stats"; n=$(wc -l < "$d/stats" | tr -d ' '); [ -e "$d/stat-$n" ] && cat "$d/stat-$n";;
  "shell cat /data/local/tmp/simee-compose-trace-"*) [ -e "$d/perfetto.log" ] && cat "$d/perfetto.log";;
  "shell rm -rf "*|"shell mkdir -p "*) ;;
  "push "*) [ -e "$d/push-fails" ] && { echo "adb: error: failed to copy" >&2; exit 1; }; echo "1 file pushed";;
  *) echo "fake adb: unhandled: $*" >&2; exit 2;;
esac
"#;

impl Rig {
    fn new(tag: &str) -> Rig {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = PathBuf::from("/tmp").join(format!("sa-ct-{tag}-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("rig dir");
        write_script(&dir.join("adb"), FAKE);
        let rig = Rig { dir };
        rig.set("debuggable", "1\n");
        rig.set("sdk", "36\n");
        rig.set("dumpsys", "    flags=[ HAS_CODE ALLOW_CLEAR_USER_DATA ]\n");
        rig
    }

    fn set(&self, name: &str, text: &str) {
        std::fs::write(self.dir.join(name), text).expect("answer");
    }

    /// A recorded capture from `sim-core/testdata/compose-trace` as the answer `name`, and its pid.
    fn fixture(&self, name: &str, fixture: &str) {
        let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sim-core/testdata/compose-trace").join(fixture);
        std::fs::copy(&from, self.dir.join(name)).unwrap_or_else(|e| panic!("{}: {e}", from.display()));
    }

    fn adb(&self) -> Adb {
        Adb {
            adb: self.dir.join("adb"),
            serial: "emulator-5710".into(),
            bundletool: None,
            pid_wait: Duration::ZERO,
            deadlines: Deadlines::default(),
        }
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("adb.log"))
            .unwrap_or_default()
            .lines()
            .map(|l| l.replacen("-s emulator-5710 ", "", 1))
            .collect()
    }

    fn measure(&self, package: &str, seconds: u64, tracing_lib: Option<&Path>) -> Result<Captured, String> {
        self.adb().compose_trace(&Request { package, duration: Duration::from_secs(seconds), top: 5, tracing_lib })
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const PLAIN: &str = "dev.simee.composesample.plain";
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
    assert!(s.frames == 18 && s.update_ms > 0.0 && s.nodes.is_empty(), "{s:?}");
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
            "exec-out tail -c +5001 {dir}/perfetto-2026-11-28-21-52-33-0.perfetto-trace; tail -c +1 {dir}/perfetto-2026-11-28-22-00-00-0.perfetto-trace"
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
fn frames_without_compose_sections_are_refused_with_the_likely_reason() {
    // The Play Store's sign-in page on an API 36 user image: 13 frames in 2 s, drawn with views.
    let rig = Rig::new("views");
    rig.set("pid", "2017\n");
    rig.set("debuggable", "0\n");
    rig.fixture("trace", "no-compose-sections-views-app-user-api36.pftrace");
    let err = rig.measure("com.android.vending", 2, None).expect_err("no sections");
    assert!(
        err.starts_with("com.android.vending drew 13 frames and wrote no Compose trace section: it doesn't draw with Compose"),
        "{err}"
    );
    assert!(err.contains("<profileable android:enabled=\"false\"/>"), "{err}");
    // The same capture from a release build on a user image older than Android 12.
    rig.set("sdk", "30\n");
    let err = rig.measure("com.android.vending", 2, None).expect_err("no sections");
    assert!(err.contains("user image older than Android 12") && err.contains("<profileable android:shell=\"true\"/>"), "{err}");
    // A debuggable build's sections are recorded there, and so are any build's on userdebug: it isn't Compose.
    rig.set("dumpsys", "    flags=[ DEBUGGABLE HAS_CODE ]\n    pkgFlags=[ DEBUGGABLE HAS_CODE ]\n");
    assert!(rig.measure("com.android.vending", 2, None).expect_err("no sections").contains("it doesn't draw with Compose"));
    rig.set("dumpsys", "    flags=[ HAS_CODE ]\n");
    rig.set("debuggable", "1\n");
    assert!(rig.measure("com.android.vending", 2, None).expect_err("no sections").contains("it doesn't draw with Compose"));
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

#[test]
fn an_idle_app_measures_as_zero_and_says_so() {
    let rig = Rig::new("idle");
    rig.set("pid", "424242\n");
    rig.fixture("trace", "sections-release-compose-1.13-api36.pftrace");
    let got = rig.measure(PLAIN, 4, None).expect("measured");
    assert_eq!((got.summary.frames, got.summary.passes, got.summary.updates), (0, 0, 0));
    assert!(got.summary.limits.iter().any(|l| l.contains("drew no frame")), "{:?}", got.summary.limits);
}

#[test]
fn debuggable_is_read_from_the_flags_line() {
    assert!(is_debuggable("  Package [x]\n    flags=0x0\n    flags=[ DEBUGGABLE HAS_CODE ]\n"));
    assert!(!is_debuggable("    flags=[ HAS_CODE ALLOW_BACKUP ]\n    privateFlags=[ NOT_DEBUGGABLE_REALLY ]\n"));
}
