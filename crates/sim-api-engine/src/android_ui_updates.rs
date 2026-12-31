//! `ui_updates` on Android: which composables of a running app were re-run over a window, how
//! often, and how often they skipped, in the shape every platform answers in (iOS's is
//! `ui_trace::result`). Source `inspector`: simee's own agent attached to the app's ART runtime
//! (`sim_android::compose_inspector`, docs/research/compose-inspector.md). An app R8 minified is
//! read through its `mapping.txt` (`mapping`): the agent hooks the runtime under the app's names
//! and every node is retraced to its source name, file and line (`sim_core::r8`).
//!
//! The result is built as JSON in the shared shape; the shared `sim_core::ui_updates` types and
//! the method's row in `METHODS` come with the foundation the sources are being built against.
//!
//! Source `trace`: the Compose runtime's own trace sections in a Perfetto capture (#721,
//! `sim_android::compose_trace`, docs/research/compose-trace.md): recomposition passes, per-frame
//! work and (when the app bundles `runtime-tracing`) per-composable counts and times, with nothing
//! added to the app. It can't count skips (`skips` is null).
//!
//! Each window is kept as a `ui_updates` record of the performance store (`crate::perf::keep_ui_updates`):
//! `record` is its id, or null with the reason in `limits` when the store can't keep it.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use sim_android::compose_inspector::Capture;
use sim_android::compose_trace::Request;
use sim_android::{Android, Device};
use sim_core::compose_inspector::{self, Node};
use sim_core::perf::store::{Store, wall_ms};
use sim_core::platform::Platform;
use sim_core::r8::Mapping;
use sim_trace::compose_trace::Summary;

use crate::params::{need_str, str_param};

/// The window when `duration_s` isn't given, and the longest one: the same on every platform.
const DEFAULT_SECONDS: f64 = 5.0;
const MAX_SECONDS: f64 = 300.0;
/// The longest `trace` window: the capture's buffer is sized for 128 s of an app recomposing every
/// frame (`sim_trace::compose_trace::config`).
const TRACE_MAX_SECONDS: f64 = 120.0;
/// Names `libtracing_perfetto.so` (or the `jni` directory of `tracing-perfetto-binary`) for an
/// app that bundles Compose up to 1.12's runtime-tracing without it (source `trace`). Unset, the
/// copy `emu -provision-tracing` fetched is used.
const TRACING_LIB_VAR: &str = "SIMEE_TRACING_PERFETTO";
/// How many nodes a result lists when `top` isn't given.
const DEFAULT_TOP: usize = 50;

/// The sources this backend has.
const SOURCES: &[&str] = &["inspector", "trace"];

/// What the inspector can't see, whatever the app.
const INSPECTOR_LIMITS: &[&str] = &[
    "time: the agent counts recompositions, it doesn't time them (update_ms and total_ms are null)",
    "timeline: there is no per-frame series, and no count of Recomposer passes",
    "only restartable composables are nodes: inline ones (Column, Row, Box with content) and those that return a value have no restart group to count",
    "causes: Compose doesn't say why a composable was invalidated",
];

/// `duration_s`: a window in seconds within `(0, max]`.
fn window(p: &Value, max: f64) -> Result<Duration, String> {
    let seconds = match p.get("duration_s") {
        None | Some(Value::Null) => DEFAULT_SECONDS,
        Some(v) => v.as_f64().ok_or("duration_s must be a number of seconds")?,
    };
    if !(seconds > 0.0 && seconds <= max) {
        return Err(format!("duration_s must be more than 0 and at most {max} (it is {seconds})"));
    }
    Ok(Duration::from_secs_f64(seconds))
}

/// `top`: how many nodes to list.
fn top(p: &Value) -> Result<usize, String> {
    match p.get("top") {
        None | Some(Value::Null) => Ok(DEFAULT_TOP),
        Some(v) => {
            v.as_u64().and_then(|n| usize::try_from(n).ok()).filter(|n| *n > 0).ok_or_else(|| "top must be a positive integer".to_owned())
        }
    }
}

/// `mapping`: the app's R8 `mapping.txt` on the host, read and parsed; `None` when not given.
fn mapping(p: &Value) -> Result<Option<Mapping>, String> {
    let Some(path) = str_param(p, "mapping") else { return Ok(None) };
    let text = std::fs::read_to_string(path).map_err(|e| format!("mapping {path}: {e}"))?;
    Mapping::parse(&text).map(Some).map_err(|e| format!("mapping {path}: {e}"))
}

/// The source to measure with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Inspector,
    Trace,
}

/// What a call measures, read before the device is asked: a front end and the schema's defaults
/// test go through the same reader as the server.
#[derive(Debug, PartialEq, Eq)]
pub struct Options {
    pub source: Source,
    pub window: Duration,
    pub top: usize,
}

/// `source`, `duration_s` and `top`, each checked against the source's limits.
pub fn options(p: &Value) -> Result<Options, String> {
    // `backend` picks the path of iOS's source uikit (#741); every Android source has one.
    crate::backend::refuse_on_bypass("ui_updates", p, "on Android")?;
    let (source, max) = match str_param(p, "source").unwrap_or("inspector") {
        "inspector" => (Source::Inspector, MAX_SECONDS),
        "trace" => (Source::Trace, TRACE_MAX_SECONDS),
        ios @ ("instruments" | "uikit") => {
            return Err(format!(
                "source `{ios}` is an iOS device's (instruments: xctrace's SwiftUI template; uikit: UIKit's update signposts); an Android app's sources are: {}",
                SOURCES.join(", ")
            ));
        }
        other => return Err(format!("unknown source `{other}` for an Android device; its sources are: {}", SOURCES.join(", "))),
    };
    Ok(Options { source, window: window(p, max)?, top: top(p)? })
}

/// `ui_updates {device, app, source?, duration_s?, top?, mapping?}` for a running Android device.
pub fn call(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let app = need_str(p, "app")?;
    let Options { source, window, top } = options(p)?;
    match source {
        Source::Inspector => {
            // A minified app: the agent hooks the runtime under the app's names, and the counts
            // are named through the same file.
            let mapping = mapping(p)?;
            let runtime = mapping.as_ref().map(compose_inspector::runtime_names).transpose()?;
            let adb = d.adb(android)?;
            let sdk = android.env.sdk_root.clone();
            let called = wall_ms();
            let mut capture = adb.compose_inspect_with(app, window, runtime.as_ref(), &mut |abi| {
                sim_android::compose_inspector::agent(sdk.as_deref(), abi)
            })?;
            if let Some(mapping) = &mapping {
                capture.report = compose_inspector::retrace(&capture.report, mapping);
            }
            let mut result = inspector_result(app, &capture, top, mapping.is_some());
            crate::perf::keep_ui_updates(
                store(),
                &d.info.udid,
                Platform::Android,
                "simee",
                span(called, wall_ms(), &capture),
                None,
                &mut result,
            );
            Ok(result)
        }
        Source::Trace => {
            let tracing_lib = std::env::var_os(TRACING_LIB_VAR).filter(|v| !v.is_empty()).map(PathBuf::from);
            // What `emu -provision-tracing` fetched, used when the variable is unset.
            let tracing_root = android.env.sdk_root.as_deref().map(emu_sdk::tracing::root);
            let request =
                Request { package: app, duration: window, top, tracing_lib: tracing_lib.as_deref(), tracing_root: tracing_root.as_deref() };
            let captured = d.adb(android)?.compose_trace(&request)?;
            let mut result = trace_result(app, &captured.summary);
            let span = trace_span(captured.started_ms, captured.summary.duration_ms, wall_ms());
            crate::perf::keep_ui_updates(store(), &d.info.udid, Platform::Android, "simee", span, None, &mut result);
            Ok(result)
        }
    }
}

/// The perf store windows are kept in. Tests use a directory of their own.
fn store() -> Result<Store, String> {
    #[cfg(any(test, feature = "testing"))]
    {
        static ROOT: std::sync::OnceLock<crate::PrivateStateDir> = std::sync::OnceLock::new();
        let root = ROOT.get_or_init(|| crate::private_state_dir("uiupd-perf").expect("a private dir for the test"));
        Ok(Store::new(root.path().to_owned()))
    }
    #[cfg(not(any(test, feature = "testing")))]
    crate::perf::host_store()
}

/// The window's `[t0, t1]` in Unix ms, from the call's start and end on the host's clock: it opens
/// once every process answered `start` and lasts as long as the agent measured, within the call.
fn span(called: i64, returned: i64, capture: &Capture) -> (i64, i64) {
    let returned = returned.max(called);
    let t0 = (called + capture.attach.as_millis() as i64).min(returned);
    let window = (capture.report.window_ns / 1_000_000) as i64;
    (t0, t0.saturating_add(window).min(returned))
}

/// A trace window's `[t0, t1]` in Unix ms: from when `perfetto` started (after the app's tracer
/// was turned on, not when the call came in) for the window's length, within the call.
fn trace_span(started: i64, duration_ms: u64, returned: i64) -> (i64, i64) {
    let returned = returned.max(started);
    (started, started.saturating_add(i64::try_from(duration_ms).unwrap_or(i64::MAX)).min(returned))
}

/// One inspector window in the shared shape. `mapped`: its names came through a mapping file.
fn inspector_result(app: &str, capture: &Capture, top: usize, mapped: bool) -> Value {
    let report = &capture.report;
    let mut nodes: Vec<&Node> = report.nodes.iter().collect();
    // Most recompositions first; among equals the one that skipped more, then by name and place.
    nodes.sort_by(|a, b| {
        (b.updates(), b.skips, a.name(), a.file.as_str(), a.line).cmp(&(a.updates(), a.skips, b.name(), b.file.as_str(), b.line))
    });
    let listed: Vec<Value> = nodes
        .iter()
        .take(top)
        .map(|n| {
            json!({
                "name": n.name(), "file": n.source_file(), "line": n.source_line(), "updates": n.updates(), "skips": n.skips,
                "total_ms": null, "causes": [],
            })
        })
        .collect();
    let mut limits: Vec<String> = INSPECTOR_LIMITS.iter().map(|l| (*l).to_owned()).collect();
    if !report.lambdas_by_class {
        limits.push("composable lambdas are one node, ComposableLambdaImpl.invoke: the agent could not tell them apart in this app".into());
    } else if report.lambda_unresolved > 0 {
        limits.push(format!(
            "{} lambda starts are under ComposableLambdaImpl.invoke: their lambda could not be read",
            report.lambda_unresolved
        ));
    }
    if report.dropped > 0 {
        limits.push(format!("{} events were not counted: the app has more composables than the agent's table holds", report.dropped));
    }
    let unnamed = nodes.iter().filter(|n| n.source_file().is_none()).count();
    if mapped && unnamed > 0 {
        limits.push(format!("{unnamed} nodes keep the app's minified names: the mapping file doesn't know them (is it this build's?)"));
    } else if !nodes.is_empty() && unnamed == nodes.len() {
        limits
            .push("no source files or lines: the app's build (R8) replaced them with a map id; pass its mapping file as `mapping`".into());
    }
    limits.extend(capture.notes.iter().cloned());
    json!({
        "platform": "android",
        "framework": "compose",
        "source": "inspector",
        "app": app,
        "duration_ms": report.window_ns / 1_000_000,
        "exact": report.dropped == 0,
        "frames": capture.frames,
        "passes": null,
        "updates": nodes.iter().map(|n| n.updates()).sum::<u64>(),
        "skips": nodes.iter().map(|n| n.skips).sum::<u64>(),
        "update_ms": null,
        "nodes": listed,
        "truncated": nodes.len().saturating_sub(top),
        "per_frame": null,
        // The `ui_updates` record's id, once `call` keeps it.
        "record": null,
        "limits": limits,
    })
}

/// Milliseconds to the microsecond: sums of nanoseconds otherwise print as `0.1655409999999998`.
fn ms(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

/// A `trace` window's summary in the shared shape.
fn trace_result(app: &str, s: &Summary) -> Value {
    let nodes: Vec<Value> = s
        .nodes
        .iter()
        .map(|n| {
            json!({
                "name": n.name, "file": n.file, "line": n.line, "updates": n.updates, "skips": null,
                "total_ms": ms(n.total_ms), "causes": n.causes,
            })
        })
        .collect();
    let per_frame: Vec<Value> =
        s.per_frame.iter().map(|f| json!({"t_ms": ms(f.t_ms), "updates": f.updates, "update_ms": ms(f.update_ms)})).collect();
    json!({
        "platform": "android",
        "framework": "compose",
        "source": "trace",
        "app": app,
        "duration_ms": s.duration_ms,
        "exact": s.exact,
        "frames": s.frames,
        "passes": s.passes,
        "updates": s.updates,
        "skips": null,
        "update_ms": ms(s.update_ms),
        "nodes": nodes,
        "truncated": s.truncated,
        "per_frame": per_frame,
        // The `ui_updates` record's id, once `call` keeps it.
        "record": null,
        "limits": s.limits,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use serde_json::{Value, json};
    use sim_android::compose_inspector::Capture;
    use sim_android::testing::{compose_guest, fake_emulator};
    use sim_core::compose_inspector::{self, Report};

    use super::*;
    use crate::android::Session;

    const DEBUG_1_13: &str = include_str!("../../sim-core/testdata/compose-inspector-sample-debug-1.13.txt");
    const RELEASE_R8: &str = include_str!("../../sim-core/testdata/compose-inspector-sample-release-r8.txt");

    fn capture(report: Report) -> Capture {
        Capture {
            report,
            processes: vec!["dev.simee.composesample.debug".into()],
            frames: Some(347),
            attach: Duration::from_millis(200),
            notes: Vec::new(),
        }
    }

    /// A session with one booted AVD, `phone`, whose adb is the inspector's guest.
    fn session(tag: &str, flags: &[&str]) -> (Session, sim_core::scratch::Scratch, sim_android::testing::FakeEmulator) {
        let root = sim_core::scratch::Scratch::short(&format!("sa-uiupd-{tag}"));
        let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        android.create("phone", "system-images;android-36;google_apis;x86_64", None).expect("create");
        compose_guest(&root.join("sdk/platform-tools"), flags);
        let emulator = fake_emulator(&android, "phone");
        (Session::with(android), root, emulator)
    }

    fn run(s: &mut Session, p: Value) -> Result<Value, String> {
        crate::android::call(s, "ui_updates", &p, "phone")
    }

    #[test]
    fn a_window_on_a_device_answers_in_the_shared_shape() {
        let (mut s, root, _emulator) = session("ok", &["pushed"]);
        let before = wall_ms();
        let mut r = run(&mut s, json!({"app": "com.example.app", "duration_s": 0.01})).expect("ui_updates");
        let after = wall_ms();
        let id = r["record"].as_str().expect("a record id").to_owned();
        r["record"] = Value::Null;
        assert_eq!(
            r,
            json!({
                "platform": "android",
                "framework": "compose",
                "source": "inspector",
                "app": "com.example.app",
                "duration_ms": 2000,
                "exact": true,
                "frames": 123,
                "passes": null,
                // Two processes ran Counter: 5 starts and 2 skips in each.
                "updates": 6,
                "skips": 4,
                "update_ms": null,
                "nodes": [{"name": "Counter", "file": "Main.kt", "line": 12, "updates": 6, "skips": 4, "total_ms": null, "causes": []}],
                "truncated": 0,
                "per_frame": null,
                "record": null,
                "limits": INSPECTOR_LIMITS,
            })
        );
        // The window is a `ui_updates` record of the store: `perf_records` lists it, with the
        // device, the package and a span inside the call, and its artifact is the answer.
        let store = store().expect("store");
        let listed =
            crate::perf::call_in(&store, "perf_records", &json!({"kind": "ui_updates", "app": "com.example.app"}), after, &mut |_| Ok(()))
                .expect("perf_records");
        let m = listed["records"].as_array().expect("records").iter().find(|m| m["id"] == json!(id)).expect("listed").clone();
        assert_eq!(
            (m["kind"].clone(), m["device"].clone(), m["platform"].clone(), m["app"].clone(), m["format"].clone()),
            (json!("ui_updates"), json!("phone"), json!("android"), json!("com.example.app"), json!("json"))
        );
        let (t0, t1) = (m["t0"].as_i64().expect("t0"), m["t1"].as_i64().expect("t1"));
        assert!(before <= t0 && t0 <= t1 && t1 <= after, "{before} {t0} {t1} {after}");
        assert_eq!((m["summary"]["updates"].clone(), m["summary"]["skips"].clone()), (json!(6), json!(4)));
        let artifact: Value =
            serde_json::from_slice(&std::fs::read(m["artifact"].as_str().expect("artifact")).expect("read")).expect("json");
        assert_eq!((artifact["record"].clone(), artifact["nodes"].clone()), (json!(id), r["nodes"].clone()));
        // The source can be named, and the others are refused with what there is.
        assert!(run(&mut s, json!({"app": "com.example.app", "duration_s": 0.01, "source": "inspector"})).is_ok());
        let err = run(&mut s, json!({"app": "com.example.app", "source": "sampler"})).expect_err("unknown source");
        assert_eq!(err, "unknown source `sampler` for an Android device; its sources are: inspector, trace");
        let err = run(&mut s, json!({"app": "com.example.app", "source": "instruments"})).expect_err("an iOS source");
        assert!(err.starts_with("source `instruments` is an iOS device's"), "{err}");
        let err = run(&mut s, json!({"app": "com.example.app", "source": "uikit"})).expect_err("an iOS source");
        assert!(err.starts_with("source `uikit` is an iOS device's"), "{err}");
        let err = run(&mut s, json!({"app": "com.example.app", "backend": "stock"})).expect_err("one path");
        assert!(err.contains("on Android has one path"), "{err}");
        std::fs::remove_dir_all(&root).ok();
    }

    /// `ui_updates` against a running AVD: `SIMEE_E2E_AVD` names it and `SIMEE_UI_UPDATES_APP` a
    /// running Compose app on it that takes an agent (the sample in `tests/compose-sample`, debug
    /// build). Drive the app during the window for counts; the shape holds either way.
    #[test]
    #[ignore = "needs a running AVD: SIMEE_E2E_AVD and SIMEE_UI_UPDATES_APP"]
    fn ui_updates_on_a_device() {
        let (Ok(avd), Ok(app)) = (std::env::var("SIMEE_E2E_AVD"), std::env::var("SIMEE_UI_UPDATES_APP")) else {
            panic!("set SIMEE_E2E_AVD and SIMEE_UI_UPDATES_APP");
        };
        let seconds: f64 = std::env::var("SIMEE_UI_UPDATES_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(3.0);
        let mut s = Session::default();
        let started = std::time::Instant::now();
        let r =
            crate::android::call(&mut s, "ui_updates", &json!({"app": app, "duration_s": seconds, "top": 30}), &avd).expect("ui_updates");
        println!("took {:?} for a {seconds} s window\n{}", started.elapsed(), serde_json::to_string_pretty(&r).expect("json"));
        assert_eq!(
            (r["platform"].clone(), r["framework"].clone(), r["source"].clone()),
            (json!("android"), json!("compose"), json!("inspector"))
        );
        let window = r["duration_ms"].as_f64().expect("duration_ms");
        assert!((window - seconds * 1000.0).abs() < 1500.0, "the window was {window} ms");
        let nodes = r["nodes"].as_array().expect("nodes");
        let total: u64 = nodes.iter().map(|n| n["updates"].as_u64().expect("updates")).sum();
        assert!(total <= r["updates"].as_u64().expect("updates"));
        assert!(r["skips"].is_u64() && r["exact"] == json!(true) && r["record"].is_string());
        // A second window starts from zero: nothing of the first is in it unless it happens again.
        let quiet = crate::android::call(&mut s, "ui_updates", &json!({"app": app, "duration_s": 0.3}), &avd).expect("again");
        assert!(quiet["duration_ms"].as_u64().expect("duration_ms") < 1500);
    }

    /// A minified app read through its mapping file: the agent gets the runtime's minified names,
    /// and the counts come back under the source names, with files and lines.
    #[test]
    fn a_minified_app_is_read_through_its_mapping_file() {
        let (mut s, root, _emulator) = session("r8", &["pushed"]);
        let tools = root.join("sdk/platform-tools");
        let minified = "simee-compose-inspector 1\nstatus ok\nruntime Luo;\nenv best_effort\nlambdas merged\nwindow_ns 2000000000\nevents 7\ncallback_ns 9000\ndropped 0\nlambda_unresolved 0\nnode fn 5 2 1 Lt00; n (Luo;I)V r8-map-id-c97dc44\nend\n";
        std::fs::write(tools.join("stop.txt"), minified).expect("stop");
        let mapping = root.join("mapping.txt");
        std::fs::write(&mapping, include_str!("../../sim-core/testdata/compose-sample-release-mapping.txt")).expect("mapping");
        let r =
            run(&mut s, json!({"app": "com.example.app", "duration_s": 0.01, "mapping": mapping.to_string_lossy()})).expect("ui_updates");
        assert_eq!(
            r["nodes"],
            json!([{"name": "Screen", "file": "MainActivity.kt", "line": 68, "updates": 6, "skips": 4, "total_ms": null, "causes": []}])
        );
        let limits: Vec<&str> = r["limits"].as_array().expect("limits").iter().filter_map(Value::as_str).collect();
        assert!(!limits.iter().any(|l| l.contains("minified names") || l.contains("map id")), "{limits:?}");
        let log = std::fs::read_to_string(tools.join("adb.log")).expect("log");
        let start = log.lines().find(|l| l.contains("=start,")).expect("start");
        assert!(start.contains("$p.txt',Luo;,U,P'"), "{start}");

        // A mapping that doesn't know a node says so.
        std::fs::write(tools.join("stop.txt"), minified.replace("Lt00; n", "Lt00; zz")).expect("stop");
        let r =
            run(&mut s, json!({"app": "com.example.app", "duration_s": 0.01, "mapping": mapping.to_string_lossy()})).expect("ui_updates");
        assert_eq!(r["nodes"][0]["name"], json!("t00.zz"));
        let limits: Vec<&str> = r["limits"].as_array().expect("limits").iter().filter_map(Value::as_str).collect();
        assert!(
            limits.contains(&"1 nodes keep the app's minified names: the mapping file doesn't know them (is it this build's?)"),
            "{limits:?}"
        );

        // A file that is missing, isn't a mapping or names no composer is refused before the device is asked.
        let calls = || std::fs::read_to_string(tools.join("adb.log")).expect("log").lines().count();
        let before = calls();
        let missing = root.join("none.txt");
        let err = run(&mut s, json!({"app": "com.example.app", "mapping": missing.to_string_lossy()})).expect_err("missing");
        assert!(err.starts_with(&format!("mapping {}: ", missing.display())), "{err}");
        std::fs::write(&missing, "hello\n").expect("junk");
        let err = run(&mut s, json!({"app": "com.example.app", "mapping": missing.to_string_lossy()})).expect_err("junk");
        assert_eq!(err, format!("mapping {}: mapping line 1: not a class line", missing.display()));
        // A read-only tool never echoes a host file: the secret on a bad line stays out of the error.
        std::fs::write(&missing, "hunter2-secret-token\n").expect("secret");
        let err = run(&mut s, json!({"app": "com.example.app", "mapping": missing.to_string_lossy()})).expect_err("secret");
        assert!(!err.contains("hunter2"), "{err}");
        std::fs::write(&missing, "a.B -> c:\n").expect("no composer");
        let err = run(&mut s, json!({"app": "com.example.app", "mapping": missing.to_string_lossy()})).expect_err("no composer");
        assert!(err.starts_with("the mapping file has no Compose composer"), "{err}");
        assert_eq!(calls(), before, "no adb call for a bad mapping");
        std::fs::remove_dir_all(&root).ok();
    }

    /// The store failing never fails the measurement: `record` is null and `limits` says why.
    #[test]
    fn a_window_the_store_cant_keep_still_answers() {
        let result = || inspector_result("com.example.app", &capture(compose_inspector::parse(DEBUG_1_13).expect("report")), 5, false);
        let mut r = result();
        crate::perf::keep_ui_updates(
            Err("no performance store: set SIMEE_PERF_DIR or HOME to an absolute path".into()),
            "phone",
            Platform::Android,
            "simee",
            (1, 2),
            None,
            &mut r,
        );
        assert!(r["record"].is_null());
        assert_eq!(
            r["limits"].as_array().expect("limits").last(),
            Some(&json!(
                "record: this window wasn't kept in the performance store: no performance store: set SIMEE_PERF_DIR or HOME to an absolute path"
            ))
        );
        let mut whole = result();
        whole["limits"] = r["limits"].clone();
        whole["record"] = Value::Null;
        assert_eq!(r, whole, "the measurement is all there");

        // A store whose `records_gb` is 0 refuses every record, and keeps nothing.
        let root = sim_core::scratch::Scratch::short("sa-uiupd-refused");
        let refusing = Store::new(&root);
        refusing.set_retention(&sim_core::perf::tier::Retention { records_gb: 0.0, ..Default::default() }).expect("retention");
        let mut r = result();
        crate::perf::keep_ui_updates(Ok(refusing.clone()), "phone", Platform::Android, "simee", (1, 2), None, &mut r);
        assert!(r["record"].is_null());
        let why = r["limits"].as_array().expect("limits").last().and_then(Value::as_str).expect("a reason").to_owned();
        assert!(why.starts_with("record: this window wasn't kept in the performance store: ") && why.contains("records_gb"), "{why}");
        assert!(refusing.records().all().expect("all").is_empty());
        assert!(std::fs::read_dir(root.join("records/phone")).map_or(true, |mut d| d.next().is_none()), "nothing left behind");
    }

    #[test]
    fn the_span_is_the_window_inside_the_call() {
        let mut c = capture(compose_inspector::parse(DEBUG_1_13).expect("report"));
        c.report.window_ns = 5_000_000_000;
        // 200 ms to attach, a 5 s window, then the stop: the window is [200, 5200] after the call.
        assert_eq!(span(1_000, 7_000, &c), (1_200, 6_200));
        // A clock that disagrees with the agent never puts the span outside the call.
        assert_eq!(span(1_000, 2_000, &c), (1_200, 2_000));
        assert_eq!(span(1_000, 1_100, &c), (1_100, 1_100));
        assert_eq!(span(1_000, 900, &c), (1_000, 1_000));
    }

    #[test]
    fn a_trace_span_starts_when_perfetto_did_and_stays_inside_the_call() {
        // perfetto started at 1_500 (after the tracers were turned on), a 5 s window, back at 7_000.
        assert_eq!(trace_span(1_500, 5_000, 7_000), (1_500, 6_500));
        // A window longer than the host saw never ends after the call returned.
        assert_eq!(trace_span(1_500, 5_000, 3_000), (1_500, 3_000));
        assert_eq!(trace_span(1_500, 5_000, 1_000), (1_500, 1_500));
        assert_eq!(trace_span(1_500, u64::MAX, 9_000), (1_500, 9_000));
    }

    #[test]
    fn what_the_device_refuses_is_the_callers_error() {
        let (mut s, root, _emulator) = session("closed", &["closed", "norunas"]);
        let err = run(&mut s, json!({"app": "com.example.app", "duration_s": 0.01})).expect_err("no agent");
        assert!(err.starts_with("com.example.app doesn't take an agent"), "{err}");
        assert_eq!(run(&mut s, json!({"app": "com.example.none"})), Err("com.example.none is not running: start it, then measure".into()));
        assert_eq!(run(&mut s, json!({})), Err("missing string parameter `app`".into()));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn the_window_and_top_parameters_are_checked_before_the_device_is_asked() {
        let window_ = |p: &Value| window(p, MAX_SECONDS);
        assert_eq!(window_(&json!({})), Ok(Duration::from_secs(5)));
        assert_eq!(window_(&json!({"duration_s": 0.5})), Ok(Duration::from_millis(500)));
        assert_eq!(window_(&json!({"duration_s": 300})), Ok(Duration::from_secs(300)));
        for bad in [json!(0), json!(-1), json!(301), json!("5")] {
            assert!(window_(&json!({"duration_s": bad})).is_err(), "{bad}");
        }
        assert_eq!(window(&json!({"duration_s": 120}), TRACE_MAX_SECONDS), Ok(Duration::from_secs(120)));
        assert!(window(&json!({"duration_s": 121}), TRACE_MAX_SECONDS).is_err());
        assert_eq!((top(&json!({})), top(&json!({"top": 3}))), (Ok(50), Ok(3)));
        assert!(top(&json!({"top": 0})).is_err() && top(&json!({"top": "x"})).is_err());
    }

    /// The sample app's real report: sorted by recompositions, trimmed by `top`, totals over all.
    #[test]
    fn nodes_are_sorted_by_recompositions_and_trimmed_to_top() {
        let report = compose_inspector::parse(DEBUG_1_13).expect("report");
        let all = report.nodes.len();
        let r = inspector_result("dev.simee.composesample.debug", &capture(report), 5, false);
        let nodes = r["nodes"].as_array().expect("nodes");
        assert_eq!(nodes.len(), 5);
        assert_eq!(r["truncated"], json!(all - 5));
        let updates: Vec<u64> = nodes.iter().map(|n| n["updates"].as_u64().expect("updates")).collect();
        assert!(updates.windows(2).all(|w| w[0] >= w[1]), "{updates:?}");
        // The animation's composables lead: one recomposition a frame.
        let names: Vec<&str> = nodes.iter().take(3).map(|n| n["name"].as_str().expect("name")).collect();
        assert_eq!(names, ["Box", "Pulse", "PulseBar"]);
        assert_eq!(
            nodes[1],
            json!({"name": "Pulse", "file": "MainActivity.kt", "line": 140, "updates": nodes[1]["updates"], "skips": 0, "total_ms": null, "causes": []})
        );
        // Totals cover the nodes `top` left out too.
        let whole =
            inspector_result("dev.simee.composesample.debug", &capture(compose_inspector::parse(DEBUG_1_13).expect("report")), 1000, false);
        assert_eq!(whole["truncated"], json!(0));
        assert_eq!(r["updates"], whole["updates"]);
        assert_eq!(r["skips"], whole["skips"]);
        let listed: u64 = whole["nodes"].as_array().expect("nodes").iter().map(|n| n["updates"].as_u64().expect("updates")).sum();
        assert_eq!(whole["updates"], json!(listed));
        assert_eq!((r["frames"].clone(), r["duration_ms"].clone(), r["exact"].clone()), (json!(347), json!(7749), json!(true)));
        assert_eq!(r["limits"], json!(INSPECTOR_LIMITS));
    }

    #[test]
    fn limits_say_what_this_app_hid() {
        // An R8 build read with the runtime's names given by hand: counted, but nothing is named.
        let mut c = capture(compose_inspector::parse(RELEASE_R8).expect("report"));
        c.notes.push("com.example.app:remote doesn't take an agent and was not counted".into());
        c.report.dropped = 3;
        let r = inspector_result("dev.simee.composesample.release", &c, 50, false);
        assert_eq!(r["exact"], json!(false));
        let limits: Vec<&str> = r["limits"].as_array().expect("limits").iter().filter_map(Value::as_str).collect();
        assert_eq!(&limits[..INSPECTOR_LIMITS.len()], INSPECTOR_LIMITS);
        assert_eq!(
            &limits[INSPECTOR_LIMITS.len()..],
            [
                "composable lambdas are one node, ComposableLambdaImpl.invoke: the agent could not tell them apart in this app",
                "3 events were not counted: the app has more composables than the agent's table holds",
                "no source files or lines: the app's build (R8) replaced them with a map id; pass its mapping file as `mapping`",
                "com.example.app:remote doesn't take an agent and was not counted",
            ]
        );
        assert!(r["nodes"].as_array().expect("nodes").iter().all(|n| n["file"].is_null() && n["line"].is_null()));

        let mut c = capture(compose_inspector::parse(DEBUG_1_13).expect("report"));
        c.report.lambda_unresolved = 2;
        let r = inspector_result("a.b", &c, 50, false);
        assert_eq!(
            r["limits"].as_array().expect("limits").last(),
            Some(&json!("2 lambda starts are under ComposableLambdaImpl.invoke: their lambda could not be read"))
        );
    }

    /// Source `trace` (#721): recorded Perfetto captures behind a fake adb.
    mod trace {
        use std::path::Path;

        use serde_json::{Value, json};
        use sim_android::testing::{FAKE_COMPOSE_ADB, FakeEmulator, fake_emulator, write_script};

        use super::super::*;

        /// A running AVD whose adb is the compose-trace fake (`sim_android::testing`), answering a
        /// capture with a recorded one from `sim-trace/testdata/compose-trace`.
        struct Rig {
            root: sim_core::scratch::Scratch,
            android: sim_android::Android,
            _emulator: FakeEmulator,
        }

        impl Rig {
            fn new(tag: &str, pid: u32, capture: &str) -> Rig {
                let root = sim_core::scratch::Scratch::short(&format!("sa-uiupd-trace-{tag}"));
                let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
                std::fs::create_dir_all(&image).expect("image dir");
                std::fs::write(image.join("system.img"), b"s").expect("system.img");
                std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n")
                    .expect("props");
                let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
                android.running_dir = Some(root.join("running"));
                android.create("phone", "system-images;android-36;google_apis;x86_64", None).expect("create");
                let tools = root.join("sdk/platform-tools");
                std::fs::create_dir_all(&tools).expect("platform-tools");
                write_script(&tools.join("adb"), FAKE_COMPOSE_ADB);
                for (name, text) in [
                    ("pid", format!("{pid}\n")),
                    ("debuggable", "1\n".into()),
                    ("sdk", "36\n".into()),
                    ("dumpsys", "flags=[ HAS_CODE ]\n".into()),
                ] {
                    std::fs::write(tools.join(name), text).expect("answer");
                }
                let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sim-trace/testdata/compose-trace");
                std::fs::copy(fixtures.join(capture), tools.join("trace")).expect("fixture");
                let emulator = fake_emulator(&android, "phone");
                Rig { root, android, _emulator: emulator }
            }

            fn set(&self, name: &str, text: &str) {
                std::fs::write(self.root.join("sdk/platform-tools").join(name), text).expect("answer");
            }

            fn ui_updates(&self, p: Value) -> Result<Value, String> {
                call(&self.android, &self.android.device("phone")?, &p)
            }
        }

        #[test]
        fn a_capture_becomes_the_shared_result_with_null_where_the_trace_says_nothing() {
            let rig = Rig::new("plain", 14293, "sections-release-compose-1.13-api36.pftrace");
            let got =
                rig.ui_updates(json!({"app": "dev.simee.composesample.plain", "duration_s": 4, "source": "trace"})).expect("ui_updates");
            for (key, want) in [
                ("platform", json!("android")),
                ("framework", json!("compose")),
                ("source", json!("trace")),
                ("app", json!("dev.simee.composesample.plain")),
                ("duration_ms", json!(4000)),
                ("exact", json!(true)),
                ("frames", json!(8)),
                ("passes", json!(8)),
                ("updates", json!(8)),
                ("skips", Value::Null),
                ("nodes", json!([])),
                ("truncated", json!(0)),
            ] {
                assert_eq!(got[key], want, "{key}");
            }
            assert_eq!(got["update_ms"], json!(4.152), "to the microsecond");
            // The window is a `ui_updates` record of the store, as the inspector's are.
            let id = got["record"].as_str().expect("a record id");
            let store = store().expect("store");
            let listed = crate::perf::call_in(
                &store,
                "perf_records",
                &json!({"kind": "ui_updates", "app": "dev.simee.composesample.plain"}),
                wall_ms(),
                &mut |_| Ok(()),
            )
            .expect("perf_records");
            let m = listed["records"].as_array().expect("records").iter().find(|m| m["id"] == json!(id)).expect("listed").clone();
            assert_eq!(
                (m["device"].clone(), m["summary"]["source"].clone(), m["summary"]["skips"].clone()),
                (json!("phone"), json!("trace"), Value::Null)
            );
            let frames = got["per_frame"].as_array().expect("per_frame");
            assert_eq!(frames.len(), 8);
            assert!(frames.iter().all(|f| f["updates"] == 1 && f["t_ms"].is_number() && f["update_ms"].is_number()), "{frames:?}");
            let limits: Vec<&str> = got["limits"].as_array().expect("limits").iter().filter_map(Value::as_str).collect();
            assert!(
                limits.iter().any(|l| l.contains("skips aren't counted")) && limits.iter().any(|l| l.contains("runtime-tracing")),
                "{limits:?}"
            );
            // Every key of the shared shape, and no other.
            let mut keys: Vec<&str> = got.as_object().expect("an object").keys().map(String::as_str).collect();
            keys.sort_unstable();
            assert_eq!(
                keys,
                [
                    "app",
                    "duration_ms",
                    "exact",
                    "frames",
                    "framework",
                    "limits",
                    "nodes",
                    "passes",
                    "per_frame",
                    "platform",
                    "record",
                    "skips",
                    "source",
                    "truncated",
                    "update_ms",
                    "updates"
                ]
            );
        }

        #[test]
        fn nodes_carry_name_file_line_counts_time_and_causes_and_top_cuts_them() {
            let rig = Rig::new("named", 14347, "sdk-names-release-compose-1.12-api36.pftrace");
            rig.set("ENABLE_TRACING", "Broadcast completed: result=1, data=\"{\"exitCode\":1,\"requiredVersion\":\"1.0.1\"}\"\n");
            let got = rig
                .ui_updates(json!({"app": "dev.simee.composesample.legacy", "duration_s": 4, "source": "trace", "top": 3}))
                .expect("ui_updates");
            let nodes = got["nodes"].as_array().expect("nodes");
            assert_eq!((nodes.len(), &got["truncated"]), (3, &json!(7)));
            let counter = nodes.iter().find(|n| n["name"] == "dev.simee.composesample.CounterText").expect("CounterText");
            assert_eq!(
                (&counter["file"], &counter["line"], &counter["updates"], &counter["skips"]),
                (&json!("MainActivity.kt"), &json!(94), &json!(8), &Value::Null)
            );
            assert!(counter["total_ms"].as_f64().is_some_and(|ms| ms > 0.0) && counter["causes"] == json!([]));
            assert_eq!(got["updates"], json!(95));
        }

        /// `ui_updates` against a running AVD, through the backend's own dispatch: measures
        /// `SIMEE_UI_UPDATES_APP` (a running Compose app) on `SIMEE_UI_UPDATES_AVD` for
        /// `SIMEE_UI_UPDATES_SECONDS` (3) and prints the result.
        ///
        /// ```text
        /// SIMEE_UI_UPDATES_AVD=<avd> SIMEE_UI_UPDATES_APP=<package> \
        ///   cargo test -p simee-api --lib ui_updates_trace_on_a_device -- --ignored --nocapture
        /// ```
        #[test]
        #[ignore = "needs a running AVD and a running Compose app: SIMEE_UI_UPDATES_AVD, SIMEE_UI_UPDATES_APP"]
        fn ui_updates_trace_on_a_device() {
            let (Ok(avd), Ok(app)) = (std::env::var("SIMEE_UI_UPDATES_AVD"), std::env::var("SIMEE_UI_UPDATES_APP")) else {
                eprintln!("skipped: SIMEE_UI_UPDATES_AVD and SIMEE_UI_UPDATES_APP aren't set");
                return;
            };
            let seconds: f64 = std::env::var("SIMEE_UI_UPDATES_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(3.0);
            let mut s = crate::android::Session::default();
            let p = json!({"app": app, "duration_s": seconds, "top": 5, "source": "trace"});
            let got = crate::android::call(&mut s, "ui_updates", &p, &avd).expect("ui_updates");
            println!("{}", serde_json::to_string_pretty(&got).expect("json"));
            assert_eq!((&got["platform"], &got["framework"], &got["source"]), (&json!("android"), &json!("compose"), &json!("trace")));
            assert_eq!(got["duration_ms"], json!((seconds * 1000.0) as u64));
            assert!(got["frames"].is_u64() && got["passes"].is_u64() && got["per_frame"].is_array() && got["nodes"].is_array());
        }

        #[test]
        fn parameters_are_checked_before_the_device_is_asked_anything() {
            let rig = Rig::new("params", 14293, "sections-release-compose-1.13-api36.pftrace");
            let err = |p: Value| rig.ui_updates(p).expect_err("refused");
            assert_eq!(err(json!({})), "missing string parameter `app`");
            assert_eq!(
                err(json!({"app": "com.example.app", "source": "sampler"})),
                "unknown source `sampler` for an Android device; its sources are: inspector, trace"
            );
            for bad in [json!(0), json!(-1), json!(121), json!("5")] {
                let e = err(json!({"app": "com.example.app", "source": "trace", "duration_s": bad}));
                assert!(e.starts_with("duration_s must be"), "{bad}: {e}");
            }
            assert_eq!(
                err(json!({"app": "com.example.app", "source": "trace", "duration_s": 121})),
                "duration_s must be more than 0 and at most 120 (it is 121)"
            );
            assert!(err(json!({"app": "com.example.app", "source": "trace", "top": 0})).starts_with("top must be"));
            assert!(!rig.root.join("sdk/platform-tools/adb.log").exists(), "adb wasn't run");
            // The device's own refusals come through as they are.
            std::fs::remove_file(rig.root.join("sdk/platform-tools/pid")).expect("pid");
            assert_eq!(err(json!({"app": "com.example.app", "source": "trace"})), "com.example.app isn't running: launch it, then measure");
        }
    }
}
