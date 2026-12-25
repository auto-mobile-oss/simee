//! [`super`]'s tests: Android on a fake guest whose `perfetto` is a real process, by both paths, and
//! iOS on a stand-in `xctrace`.

use std::sync::atomic::{AtomicBool, Ordering};

use sim_android::Android;
use sim_android::testing::{FakeAdbd, FakeEmulator, PerfettoGuest, fake_emulator, write_script};
use sim_core::scratch::Scratch;

use super::*;
use crate::progress::{CallHooks, with_call_hooks};

const TRACE: &[u8] = include_bytes!("../../sim-trace/testdata/compose-trace/no-compose-sections-launcher-api36.pftrace");
const APP: &str = "com.example.app";

struct Rig {
    root: Scratch,
    android: Android,
    guest: PerfettoGuest,
    traces: Arc<Registry>,
    _emulator: FakeEmulator,
    _adbd: FakeAdbd,
}

impl Rig {
    fn new(tag: &str) -> Rig {
        let root = Scratch::short(&format!("sa-trace-{tag}"));
        let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        android.create("phone", "system-images;android-36;google_apis;x86_64", None).expect("create");
        let guest = PerfettoGuest::new(root.join("sdk/platform-tools"), TRACE);
        let emulator = fake_emulator(&android, "phone");
        let served = guest.clone();
        let adbd = emulator.adbd(move |line, adbd| served.through(line, adbd));
        Rig { root, android, guest, traces: Arc::default(), _emulator: emulator, _adbd: adbd }
    }

    fn store(&self) -> Store {
        Store::new(self.root.join("perf"))
    }

    fn run(&self, method: &str, p: Value) -> Result<Value, String> {
        android(&self.traces, self.store(), &self.android, "phone", method, &p)
    }

    /// No recorder and no file on the guest, no record and no directory of one here.
    fn nothing_left(&self) {
        assert!(self.guest.running().is_empty(), "perfetto still runs: {:?}", self.guest.running());
        assert!(self.guest.files().is_empty(), "{:?}", self.guest.files());
        assert_eq!(self.traces.list(None), json!({"traces": []}));
        assert!(self.store().records().list(&Default::default()).expect("records").is_empty());
        let dir = self.store().records().dir("phone", "x").expect("a record's directory");
        let kept = std::fs::read_dir(dir.parent().expect("the device's")).map_or(0, Iterator::count);
        assert_eq!(kept, 0, "a discarded trace's directory");
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "never: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn refused(platform: Platform, method: &str, p: Value) -> String {
    options(method, platform, &p).expect_err("refused")
}

#[test]
fn options_have_the_defaults_and_refuse_what_the_platform_cant_record() {
    use Platform::{Android, Ios};
    let o = options("trace_start", Android, &json!({})).expect("defaults");
    assert_eq!((o.what, o.buffer_mb, o.seconds), (What::Template(Template::System), Some(64), 30.0));
    let o = options("trace_start", Android, &json!({"categories": ["sched", "gfx"], "max_s": 2.5})).expect("categories");
    assert_eq!((o.buffer_mb, o.seconds), (Some(32), 2.5));
    // iOS's traces are big, so its default is what 256 MB holds, and a longer one is refused.
    let o = options("trace_start", Ios, &json!({"template": "cpu"})).expect("cpu");
    assert_eq!((o.buffer_mb, o.seconds), (None, 30.0));
    assert_eq!(options("trace_start", Ios, &json!({})).expect("system").seconds, 5.0);
    let e = refused(Ios, "trace", json!({"duration_s": 20}));
    assert!(e.contains("at most 5") && e.contains("MB a second"), "{e}");

    let e = refused(Ios, "trace_start", json!({"template": "frames"}));
    assert!(e.contains("simulator") && e.contains("`frames`"), "{e}");
    for platform in [Android, Ios] {
        let e = refused(platform, "trace_start", json!({"template": "hangs"}));
        assert!(e.contains("no `hangs` template") && e.contains("cpu"), "{e}");
        for template in ["app_launch", "allocations"] {
            let e = refused(platform, "trace_start", json!({"template": template}));
            assert!(e.starts_with("give `bundle_id`"), "{e}");
        }
        assert!(refused(platform, "trace", json!({})).contains("missing number parameter `duration_s`"));
        assert!(refused(platform, "trace_start", json!({"max_s": 0})).contains("at most 300"));
        assert!(refused(platform, "trace", json!({"duration_s": 301})).contains("at most 300"));
        assert!(refused(platform, "trace_start", json!({"template": "cpu", "categories": ["sched"]})).contains("not both"));
    }
    assert!(refused(Ios, "trace_start", json!({"categories": ["sched"]})).contains("Android's"));
    assert!(refused(Ios, "trace_start", json!({"buffer_mb": 8})).contains("Android's"));
    assert!(refused(Android, "trace_start", json!({"buffer_mb": 257})).contains("from 1 to 256"));
    assert!(refused(Android, "trace_start", json!({"bundle_id": "a b"})).contains("a b"));
}

/// Started, listed, stopped and stored; both paths say the same of the same trace.
#[test]
fn a_trace_is_started_stopped_and_kept_by_either_backend() {
    let rig = Rig::new("both");
    let mut summaries = Vec::new();
    for backend in ["native", "stock"] {
        let started = rig.run("trace_start", json!({"backend": backend, "template": "cpu", "bundle_id": APP, "max_s": 60})).expect("start");
        assert_eq!((&started["state"], &started["backend_used"], &started["app"]), (&json!("recording"), &json!(backend), &json!(APP)));
        let id = started["trace_id"].as_str().expect("id");
        assert_eq!(rig.guest.running().len(), 1);
        assert!(rig.guest.config().contains("duration_ms: 60000"), "the recorder has the limit too: {}", rig.guest.config());
        assert_eq!(rig.traces.list(Some("phone"))["traces"][0]["trace_id"], id);
        assert_eq!(rig.traces.list(Some("other")), json!({"traces": []}));
        let e = rig.run("trace_start", json!({"backend": backend})).expect_err("one at a time");
        assert!(e.contains(id) && e.contains("already recording"), "{e}");

        let record = rig.traces.stop(&rig.store(), id).expect("stop");
        assert!(rig.guest.running().is_empty() && rig.guest.files().is_empty());
        assert_eq!((&record["id"], &record["kind"], &record["tool"]), (&json!(id), &json!("trace"), &json!("perfetto")));
        assert_eq!((&record["tool_version"], &record["open_with"]), (&json!("v49.0"), &json!("perfetto")));
        assert_eq!(record["summary"]["ended"], "stopped");
        let artifact = record["artifact"].as_str().expect("artifact");
        assert_eq!(std::fs::read(artifact).expect("trace"), TRACE);
        // Asked again, now or by a process that never held it, it is the stored record.
        assert_eq!(rig.traces.stop(&rig.store(), id).expect("again"), record);
        assert_eq!(Registry::default().stop(&rig.store(), id).expect("from the store")["id"], id);
        let mut summary = record["summary"].clone();
        summary.as_object_mut().expect("object").remove("backend_used");
        summaries.push(summary);
    }
    assert_eq!(summaries[0], summaries[1], "native and stock");
    let e = rig.traces.stop(&rig.store(), "nope").expect_err("unknown");
    assert!(e.contains("no trace `nope`"), "{e}");
}

#[test]
fn a_trace_nobody_stops_ends_at_its_limit_and_is_kept() {
    let rig = Rig::new("limit");
    let record = rig.run("trace", json!({"duration_s": 0.3, "categories": ["sched"]})).expect("trace");
    assert_eq!((&record["summary"]["ended"], &record["summary"]["categories"]), (&json!("time_limit"), &json!(["sched"])));
    assert!(record["t1"].as_i64() >= record["t0"].as_i64().map(|t| t + 250), "{record}");
    let started = rig.run("trace_start", json!({"max_s": 0.3})).expect("start");
    let id = started["trace_id"].as_str().expect("id");
    until("kept", || rig.store().records().get(id).expect("store").is_some());
    until("not listed", || rig.traces.list(None) == json!({"traces": []}));
    assert!(rig.guest.running().is_empty() && rig.guest.files().is_empty());
}

#[test]
fn app_launch_launches_the_app_and_an_app_that_never_ran_has_no_summary() {
    let rig = Rig::new("launch");
    let record = rig.run("trace", json!({"duration_s": 0.3, "template": "app_launch", "bundle_id": APP})).expect("launch");
    let log = std::fs::read_to_string(rig.guest.dir().join("adb.log")).expect("log");
    assert!(log.contains("am start"), "{log}");
    assert_eq!(record["summary"]["template"], "app_launch");
    rig.guest.app(None);
    let record = rig.run("trace", json!({"duration_s": 0.3, "template": "frames", "bundle_id": APP})).expect("frames");
    assert!(record["summary"]["no_summary"].as_str().is_some_and(|w| w.contains("wasn't running")), "{record}");
}

#[test]
fn a_start_that_fails_says_why_and_leaves_nothing() {
    let rig = Rig::new("refuse");
    rig.guest.refuse("trace config is invalid");
    let e = rig.run("trace_start", json!({"backend": "stock"})).expect_err("refused");
    assert!(e.contains("trace config is invalid"), "{e}");
    rig.nothing_left();
}

/// Runs `method` on a thread whose caller cancels it once `ready`.
fn canceled_when(rig: &Rig, method: &str, p: Value, ready: impl Fn() -> bool) -> String {
    let canceled = Arc::new(AtomicBool::new(false));
    std::thread::scope(|scope| {
        let asked = canceled.clone();
        let call = scope.spawn(move || {
            let hooks = CallHooks { canceled: Box::new(move || asked.load(Ordering::SeqCst)), progress: Box::new(|_| {}) };
            with_call_hooks(hooks, || rig.run(method, p)).expect_err("canceled")
        });
        until("ready", ready);
        canceled.store(true, Ordering::SeqCst);
        // Held until the cancellation is in: the recorder runs, and its start hasn't answered.
        until("asked to go", || rig.traces.lock().live.iter().all(|l| l.ask == Ask::Discard));
        if rig.guest.dir().join("slow").exists() {
            rig.guest.slow(false);
        }
        call.join().expect("the call")
    })
}

#[test]
fn a_canceled_call_leaves_no_recorder_whether_it_was_starting_or_recording() {
    let rig = Rig::new("cancel");
    let e = canceled_when(&rig, "trace", json!({"duration_s": 60}), || rig.traces.list(None)["traces"][0]["state"] == "recording");
    assert!(e.contains("discarded"), "{e}");
    rig.nothing_left();
    rig.guest.slow(true);
    let e = canceled_when(&rig, "trace_start", json!({"backend": "stock"}), || !rig.guest.running().is_empty());
    assert!(e.contains("discarded"), "{e}");
    rig.nothing_left();
}

/// What a closing session and a stopping server do, to a trace that records and one that starts.
#[test]
fn ending_a_device_or_the_server_leaves_no_recorder() {
    let rig = Rig::new("close");
    rig.run("trace_start", json!({})).expect("start");
    rig.traces.discard(|t| t.device == "another");
    assert_eq!(rig.guest.running().len(), 1, "another device's session");
    rig.traces.discard(|t| t.device == "phone");
    rig.nothing_left();

    rig.guest.slow(true);
    std::thread::scope(|scope| {
        let call = scope.spawn(|| rig.run("trace_start", json!({"backend": "stock"})));
        until("the recorder", || !rig.guest.running().is_empty());
        let close = scope.spawn(|| rig.traces.close());
        until("asked to go", || rig.traces.lock().live.iter().all(|l| l.ask == Ask::Discard));
        rig.guest.slow(false);
        close.join().expect("closed");
        rig.nothing_left();
        assert!(call.join().expect("the call").expect_err("discarded").contains("discarded"));
    });
    assert!(rig.run("trace_start", json!({})).expect_err("closed").contains("shutting down"));
}

/// A stand-in `xctrace` that records until SIGINT or its limit, then saves.
const XCTRACE: &str = r#"here="$(cd "$(dirname "$0")" && pwd)"
echo "$*" >> "$here/calls.log"
out=""; limit=""; schema=""; prev=""
for a in "$@"; do
  case "$prev" in --output) out="$a" ;; --time-limit) limit="${a%ms}" ;; --xpath) schema="$a" ;; esac
  prev="$a"
done
case "$1" in
  record)
    [ -e "$here/refused" ] && { cat "$here/refused" >&2; exit 3; }
    trap 'stop=1' INT
    echo $$ > "$here/pid"
    while [ -e "$here/slow" ]; do sleep 0.02; done
    echo "Starting recording with the Time Profiler template."; echo "Ctrl-C to stop the recording"
    stop=; i=0
    while [ -z "$stop" ] && [ $((i * 20)) -lt "$limit" ]; do sleep 0.02; i=$((i+1)); done
    mkdir -p "$out"; echo "Output file saved as: $out" ;;
  export)
    case "$schema" in
      *time-profile*) cp "$here/profile.xml" "$out" ;;
      *) echo "no such table" >&2; exit 2 ;;
    esac ;;
esac
"#;

struct Mac {
    dir: Scratch,
    traces: Arc<Registry>,
}

impl Mac {
    fn new(tag: &str) -> Mac {
        let dir = Scratch::new(&format!("simee-trace-xctrace-{tag}"));
        std::fs::create_dir_all(&dir).expect("dir");
        write_script(&dir.join("xctrace"), XCTRACE);
        std::fs::write(dir.join("profile.xml"), include_str!("../../sim-trace/testdata/xctrace-time-profile-synthetic.xml"))
            .expect("fixture");
        Mac { dir, traces: Arc::default() }
    }

    fn store(&self) -> Store {
        Store::new(self.dir.join("perf"))
    }

    fn run(&self, method: &str, p: Value) -> Result<Value, String> {
        let o = options(method, Platform::Ios, &p)?;
        let recorder = Instruments {
            tool: Xctrace { program: self.dir.join("xctrace").display().to_string(), prefix: Vec::new() },
            version: Some(xc::Version { major: 27, minor: 2 }),
            template: xc::ios_template(o.template().expect("template")).expect("records"),
            subject: Subject::Everything,
            recording: None,
        };
        go(&self.traces, self.store(), method, Task::new("UDID-1", Platform::Ios, o, "stock"), Box::new(recorder))
    }

    fn running(&self) -> bool {
        let pid = std::fs::read_to_string(self.dir.join("pid")).unwrap_or_default();
        let pid = pid.trim().parse().ok().and_then(rustix::process::Pid::from_raw);
        pid.is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
    }
}

#[test]
fn an_ios_trace_is_interrupted_saved_and_summed() {
    let mac = Mac::new("ok");
    let started = mac.run("trace_start", json!({"template": "cpu"})).expect("start");
    assert!(mac.running());
    let record = mac.traces.stop(&mac.store(), started["trace_id"].as_str().expect("id")).expect("stop");
    assert!(!mac.running());
    assert_eq!((&record["tool"], &record["tool_version"]), (&json!("xctrace"), &json!("27.2")));
    assert_eq!((&record["path"], &record["open_with"]), (&json!("trace.trace"), &json!("instruments")));
    assert!(record["summary"]["functions"].as_array().is_some_and(|f| !f.is_empty()), "{record}");
    assert!(record["summary"]["limits"].to_string().contains("no app was named"), "{record}");
    let calls = std::fs::read_to_string(mac.dir.join("calls.log")).expect("calls");
    assert!(calls.contains("--time-limit 30000ms") && calls.contains("--device UDID-1"), "{calls}");
    let left: Vec<_> = std::fs::read_dir(record["dir"].as_str().expect("dir")).expect("dir").flatten().map(|e| e.file_name()).collect();
    assert_eq!(left.len(), 2, "the trace and its manifest: {left:?}");
}

#[test]
fn an_ios_trace_ends_at_its_limit_and_one_without_a_table_says_so() {
    let mac = Mac::new("limit");
    std::fs::remove_file(mac.dir.join("profile.xml")).expect("no table");
    let record = mac.run("trace", json!({"duration_s": 0.3, "template": "cpu"})).expect("trace");
    assert_eq!(record["summary"]["ended"], "time_limit");
    assert!(record["summary"]["no_summary"].as_str().is_some_and(|w| w.contains("export")), "{record}");
    std::fs::write(mac.dir.join("refused"), "Cannot find device").expect("refused");
    let e = mac.run("trace", json!({"duration_s": 0.3, "template": "cpu"})).expect_err("refused");
    assert!(e.contains("Cannot find device") && e.contains("exit 3"), "{e}");
}

#[test]
fn a_discarded_ios_trace_leaves_no_xctrace() {
    let mac = Mac::new("discard");
    mac.run("trace_start", json!({"template": "cpu"})).expect("start");
    assert!(mac.running());
    mac.traces.discard(|_| true);
    assert!(!mac.running(), "recording");
    std::fs::remove_file(mac.dir.join("pid")).expect("pid");
    std::fs::write(mac.dir.join("slow"), "").expect("slow");
    std::thread::scope(|scope| {
        let call = scope.spawn(|| mac.run("trace_start", json!({"template": "cpu"})));
        until("xctrace", || mac.running());
        mac.traces.discard(|_| true);
        assert!(!mac.running(), "starting");
        assert!(call.join().expect("the call").expect_err("discarded").contains("canceled"));
    });
    assert!(mac.store().records().list(&Default::default()).expect("records").is_empty());
}
