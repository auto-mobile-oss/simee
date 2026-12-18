//! `method_trace` on Android: ART's method tracing over a short window of a running app
//! (`sim_android::method_trace`, read by `sim_trace::art_trace`, docs/research/compose-method-trace.md).
//! Every method entry is counted, so the calls are exact, and each method has a wall time and the
//! threads that ran it; the composable functions (the methods that take the Compose compiler's
//! `Composer`) are listed apart. A debuggable app or one with `<profileable android:shell="true"/>`.
//!
//! What it costs: about 25 to 30 MB of trace a second on the device, read back over adb and
//! dropped, and the app runs slower while it is traced (`limits` says so). Nothing is kept.

use std::time::Duration;

use serde_json::{Value, json};
use sim_android::{Android, Device};
use sim_trace::art_trace::{End, MethodStat, Profile, Rank};

use crate::params::need_str;

/// The window when `duration_s` isn't given, and the longest one: a window is about 25 to 30 MB a second.
const DEFAULT_SECONDS: f64 = 3.0;
const MAX_SECONDS: f64 = 8.0;
/// How many methods and composables a result lists when `top` isn't given.
const DEFAULT_TOP: usize = 30;
const MAX_TOP: usize = 1000;

/// What a call measures, read before the device is asked.
#[derive(Debug, PartialEq)]
pub(crate) struct Options {
    pub(crate) window: Duration,
    pub(crate) top: usize,
}

/// `duration_s` (0 to 8 s) and `top`.
pub(crate) fn options(p: &Value) -> Result<Options, String> {
    let seconds = match p.get("duration_s") {
        None | Some(Value::Null) => DEFAULT_SECONDS,
        Some(v) => v.as_f64().ok_or("duration_s must be a number of seconds")?,
    };
    if !(seconds > 0.0 && seconds <= MAX_SECONDS) {
        return Err(format!(
            "duration_s must be more than 0 and at most {MAX_SECONDS} (it is {seconds}): a traced app writes about 25 to 30 MB a second"
        ));
    }
    let top = match p.get("top") {
        None | Some(Value::Null) => DEFAULT_TOP,
        Some(v) => v
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| (1..=MAX_TOP).contains(n))
            .ok_or_else(|| format!("top must be a whole number from 1 to {MAX_TOP}"))?,
    };
    Ok(Options { window: Duration::from_secs_f64(seconds), top })
}

/// `method_trace {device, app, duration_s?, top?}` for a running Android device.
pub fn call(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let app = need_str(p, "app")?;
    let Options { window, top } = options(p)?;
    let mut captured = d.adb(android)?.method_trace(app, window)?;
    captured.profile.normalize_wall(u64::try_from(window.as_micros()).ok());
    Ok(result(app, captured.pid, &captured.profile, captured.bytes, captured.cut, top))
}

/// Microseconds as milliseconds to the microsecond.
fn ms(us: u64) -> f64 {
    us as f64 / 1000.0
}

fn node(profile: &Profile, m: &MethodStat) -> Value {
    json!({
        "name": m.method.qualified(),
        "signature": m.method.signature,
        "file": (!m.method.file.is_empty()).then_some(&m.method.file),
        "calls": m.calls,
        "total_ms": ms(m.total_us),
        "self_ms": ms(m.self_us),
        "cpu_ms": ms(m.cpu_us),
        "threads": m.threads.iter().map(|t| match profile.thread_name(*t) {
            "" => format!("{t}"),
            name => name.to_owned(),
        }).collect::<Vec<_>>(),
    })
}

/// What the app draws with, from the classes the trace saw called: a composable (a function with a
/// `Composer` parameter outside the Compose runtime) says `compose`, a call into the view system
/// (the frame loop aside) without one says `view`, and a trace with neither says `unknown`. The trace's mere presence
/// of Compose runtime symbols says nothing: a View app loads them too.
fn framework(profile: &Profile, composables: bool) -> &'static str {
    // The frame loop (Choreographer, ViewRootImpl) runs in every app, an idle Compose one included.
    let plumbing = ["android.view.Choreographer", "android.view.ViewRootImpl", "android.view.DisplayEventReceiver"];
    let views = profile.methods.iter().any(|m| {
        let c = m.method.class.as_str();
        (c.starts_with("android.view.") && !plumbing.iter().any(|p| c.starts_with(p))) || c.starts_with("android.widget.")
    });
    match (composables, views) {
        (true, _) => "compose",
        (false, true) => "view",
        (false, false) => "unknown",
    }
}

/// One window in the answer's shape. `bytes` is the trace's size, `cut` that its end is missing.
fn result(app: &str, pid: u32, profile: &Profile, bytes: u64, cut: bool, top: usize) -> Value {
    let composables = profile.top(Rank::Calls, true, usize::MAX);
    let listed: Vec<Value> = composables.iter().take(top).map(|m| node(profile, m)).collect();
    let methods: Vec<Value> = profile.top(Rank::Time, false, top).iter().map(|m| node(profile, m)).collect();
    let exact = profile.end == End::Summary && !cut;
    let mut limits = vec![
        "calls are method invocations, a composable that skips is still called: the inspector's updates and skips split them".to_owned(),
        "the app runs slower while it is traced, and so do the times (about 3 ms more a frame on a trivial app)".to_owned(),
    ];
    if !exact {
        limits.push(match (&profile.end, cut) {
            (End::Capped, _) => "the trace had more records than were read: the counts stop where it was cut".to_owned(),
            _ => "the trace was cut at the read limit, before the window's end: the counts stop where it was cut".to_owned(),
        });
    }
    if profile.orphan_exits > 0 {
        limits.push(format!("{} exits belong to calls that began before the window and are not counted", profile.orphan_exits));
    }
    if composables.is_empty() {
        limits.push(
            "no composable was called: the app doesn't draw with Compose, nothing recomposed in the window, or an R8-minified build's \
             methods lost their Composer signature names (the class and method names are the obfuscated ones; see `mapping` in ui_updates)"
                .to_owned(),
        );
    }
    json!({
        "platform": "android",
        "framework": framework(profile, !composables.is_empty()),
        "source": "method_trace",
        "app": app,
        "pid": pid,
        "duration_ms": profile.window_us / 1000,
        "exact": exact,
        "trace_bytes": bytes,
        "records": profile.records,
        "calls": profile.entries,
        "composable_calls": composables.iter().map(|m| m.calls).sum::<u64>(),
        "composables": listed,
        "composables_truncated": composables.len().saturating_sub(top),
        "methods": methods,
        "methods_truncated": profile.methods.len().saturating_sub(top),
        "threads": profile.threads.iter().map(|t| json!({"id": t.id, "name": t.name, "calls": t.calls})).collect::<Vec<_>>(),
        "limits": limits,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use std::path::Path;

    use sim_android::testing::{FAKE_METHOD_TRACE_ADB, FakeEmulator, fake_emulator, write_script};

    use super::*;

    /// A running AVD whose adb is the method-trace fake, answering with the tiny synthetic trace.
    struct Rig {
        root: sim_core::scratch::Scratch,
        android: Android,
        _emulator: FakeEmulator,
    }

    impl Rig {
        fn new(tag: &str) -> Rig {
            let root = sim_core::scratch::Scratch::short(&format!("sa-mtrace-{tag}"));
            let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
            std::fs::create_dir_all(&image).expect("image dir");
            std::fs::write(image.join("system.img"), b"s").expect("system.img");
            std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
            let mut android = Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
            android.running_dir = Some(root.join("running"));
            android.create("phone", "system-images;android-36;google_apis;x86_64", None).expect("create");
            let tools = root.join("sdk/platform-tools");
            std::fs::create_dir_all(&tools).expect("platform-tools");
            write_script(&tools.join("adb"), FAKE_METHOD_TRACE_ADB);
            std::fs::write(tools.join("pid"), "4321\n").expect("pid");
            let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sim-trace/testdata/art-trace/compose-tiny.trace");
            // Written, not copied: a copy keeps the fixture's mode, read-only where a build machine
            // hands the test its inputs, and tests write over it.
            std::fs::write(tools.join("trace"), std::fs::read(fixture).expect("fixture")).expect("trace");
            let emulator = fake_emulator(&android, "phone");
            Rig { root, android, _emulator: emulator }
        }

        fn run(&self, p: Value) -> Result<Value, String> {
            call(&self.android, &self.android.device("phone")?, &p)
        }
    }

    #[test]
    fn a_window_lists_composables_by_calls_and_methods_by_time() {
        let rig = Rig::new("ok");
        let r = rig.run(json!({"app": "com.example.app", "duration_s": 0.01})).expect("method_trace");
        assert_eq!(
            (r["platform"].clone(), r["source"].clone(), r["pid"].clone(), r["exact"].clone()),
            (json!("android"), json!("method_trace"), json!(4321), json!(true))
        );
        assert_eq!((r["calls"].clone(), r["composable_calls"].clone(), r["records"].clone()), (json!(5), json!(3), json!(10)));
        let names: Vec<_> = r["composables"].as_array().expect("list").iter().map(|n| n["name"].as_str().expect("name")).collect();
        assert_eq!(names, ["com.example.MainActivityKt.PulseBar", "com.example.MainActivityKt.Pulse"]);
        let bar = &r["composables"][0];
        assert_eq!((bar["calls"].clone(), bar["total_ms"].clone(), bar["file"].clone()), (json!(2), json!(0.03), json!("MainActivity.kt")));
        assert_eq!(bar["threads"], json!(["main"]));
        let by_time: Vec<_> = r["methods"].as_array().expect("list").iter().map(|n| n["name"].as_str().expect("name")).collect();
        assert_eq!(by_time[0], "com.example.MainActivityKt.Pulse");
        assert_eq!(r["threads"][1], json!({"id": 7, "name": "RenderThread", "calls": 1}));
    }

    /// A View app's 2 s window, the way an API 36 guest writes it: wall time in milliseconds.
    #[test]
    fn a_view_apps_millisecond_trace_reads_as_two_seconds_and_names_its_framework() {
        use sim_trace::art_trace::testing::Writer;
        let rig = Rig::new("views");
        let mut w = Writer::new(14);
        w.thread(1, "main");
        w.method(0x400, "android.view.View", "draw", "(Landroid/graphics/Canvas;)V", "View.java");
        w.method(0x500, "androidx.compose.runtime.ComposerImpl", "startRestartGroup", "(I)Landroidx/compose/runtime/Composer;", "");
        w.record(1, 0x400, 0, 0, 10);
        w.record(1, 0x500, 0, 0, 20);
        w.record(1, 0x500, 1, 0, 30);
        w.record(1, 0x400, 1, 37_000, 2_050);
        w.summary();
        std::fs::write(rig.root.join("sdk/platform-tools/trace"), &w.bytes).expect("trace");
        let r = rig.run(json!({"app": "com.example.app", "duration_s": 2})).expect("method_trace");
        assert_eq!((r["framework"].clone(), r["duration_ms"].clone()), (json!("view"), json!(2050)));
        let draw = r["methods"].as_array().expect("methods").iter().find(|m| m["name"] == "android.view.View.draw").expect("draw");
        assert_eq!((draw["total_ms"].clone(), draw["cpu_ms"].clone()), (json!(2040.0), json!(37.0)));
    }

    /// An idle Compose app: a microsecond trace of an 8 s window that ends at 200 ms, with only
    /// the frame loop called. It keeps its 200 ms and names no framework.
    #[test]
    fn an_idle_apps_microsecond_trace_keeps_its_span_and_reads_unknown() {
        use sim_trace::art_trace::testing::Writer;
        let rig = Rig::new("idle");
        let mut w = Writer::new(14);
        w.thread(1, "main");
        w.method(0x600, "android.view.Choreographer", "doFrame", "(JI)V", "Choreographer.java");
        w.record(1, 0x600, 0, 0, 100);
        w.record(1, 0x600, 1, 90_000, 200_000);
        w.summary();
        std::fs::write(rig.root.join("sdk/platform-tools/trace"), &w.bytes).expect("trace");
        let r = rig.run(json!({"app": "com.example.app", "duration_s": 8})).expect("method_trace");
        assert_eq!((r["framework"].clone(), r["duration_ms"].clone()), (json!("unknown"), json!(200)));
    }

    #[test]
    fn top_cuts_each_list_and_counts_what_it_left_out() {
        let rig = Rig::new("top");
        let r = rig.run(json!({"app": "com.example.app", "duration_s": 0.01, "top": 1})).expect("method_trace");
        assert_eq!((r["composables"].as_array().expect("list").len(), r["composables_truncated"].clone()), (1, json!(1)));
        assert_eq!((r["methods"].as_array().expect("list").len(), r["methods_truncated"].clone()), (1, json!(3)));
    }

    #[test]
    fn an_app_that_isnt_profileable_is_told_what_it_needs() {
        let rig = Rig::new("empty");
        std::fs::write(rig.root.join("sdk/platform-tools/trace"), [0u8; 64]).expect("trace");
        let e = rig.run(json!({"app": "com.example.app", "duration_s": 0.01})).expect_err("nothing");
        assert!(e.contains("profileable"), "{e}");
    }

    #[test]
    fn the_window_and_top_are_checked_before_the_device_is_asked() {
        let ok = options(&json!({})).expect("defaults");
        assert_eq!((ok.window, ok.top), (Duration::from_secs(3), 30));
        assert_eq!(options(&json!({"duration_s": 8})).expect("max").window, Duration::from_secs(8));
        for bad in
            [json!({"duration_s": 0}), json!({"duration_s": 8.5}), json!({"duration_s": "3"}), json!({"top": 0}), json!({"top": 1001})]
        {
            assert!(options(&bad).is_err(), "{bad}");
        }
        let rig = Rig::new("bad");
        assert!(rig.run(json!({"app": "com.example.app", "duration_s": 60})).is_err_and(|e| e.contains("at most 8")));
        let log = std::fs::read_to_string(rig.root.join("sdk/platform-tools/adb.log")).unwrap_or_default();
        assert!(!log.contains("profile"), "{log}");
    }
}
