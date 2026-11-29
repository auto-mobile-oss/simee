//! `ui_updates` on Android: which composables of a running app were re-run over a window, how
//! often, and how often they skipped (docs/research/ui-updates.md has the shape every platform
//! answers in). Source `inspector`: simee's own agent attached to the app's ART runtime
//! (`sim_android::compose_inspector`, docs/research/compose-inspector.md). An app R8 minified is
//! read through its `mapping.txt` (`mapping`): the agent hooks the runtime under the app's names
//! and every node is retraced to its source name, file and line (`sim_core::r8`).
//!
//! The result is built as JSON in the shared shape; the shared `sim_core::ui_updates` types, the
//! method's row in `METHODS` and the record in the performance store come with the foundation
//! the sources are being built against.

use std::time::Duration;

use serde_json::{Value, json};
use sim_android::compose_inspector::Capture;
use sim_android::{Android, Device};
use sim_core::compose_inspector::{self, Node};
use sim_core::r8::Mapping;

use crate::params::{need_str, str_param};

/// The window when `duration_s` isn't given, and the longest one: the same on every platform.
const DEFAULT_SECONDS: f64 = 5.0;
const MAX_SECONDS: f64 = 300.0;
/// How many nodes a result lists when `top` isn't given.
const DEFAULT_TOP: usize = 50;

/// The sources this backend has.
const SOURCES: &[&str] = &["inspector"];

/// What the inspector can't see, whatever the app.
const INSPECTOR_LIMITS: &[&str] = &[
    "time: the agent counts recompositions, it doesn't time them (update_ms and total_ms are null)",
    "timeline: there is no per-frame series, and no count of Recomposer passes",
    "only restartable composables are nodes: inline ones (Column, Row, Box with content) and those that return a value have no restart group to count",
    "causes: Compose doesn't say why a composable was invalidated",
];

/// `duration_s`: a window in seconds within `(0, MAX_SECONDS]`.
fn window(p: &Value) -> Result<Duration, String> {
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

/// `ui_updates {device, app, source?, duration_s?, top?, mapping?}` for a running Android device.
pub fn call(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let app = need_str(p, "app")?;
    let (window, top) = (window(p)?, top(p)?);
    match str_param(p, "source").unwrap_or("inspector") {
        "inspector" => {
            // A minified app: the agent hooks the runtime under the app's names, and the counts
            // are named through the same file.
            let mapping = mapping(p)?;
            let runtime = mapping.as_ref().map(compose_inspector::runtime_names).transpose()?;
            let adb = d.adb(android)?;
            let sdk = android.env.sdk_root.clone();
            let mut capture = adb.compose_inspect_with(app, window, runtime.as_ref(), &mut |abi| {
                sim_android::compose_inspector::agent(sdk.as_deref(), abi)
            })?;
            if let Some(mapping) = &mapping {
                capture.report = compose_inspector::retrace(&capture.report, mapping);
            }
            Ok(inspector_result(app, &capture, top, mapping.is_some()))
        }
        "instruments" => {
            Err("source `instruments` is xctrace's SwiftUI template, for iOS devices; an Android app's sources are: inspector".into())
        }
        other => Err(format!("unknown source `{other}` for an Android device; its sources are: {}", SOURCES.join(", "))),
    }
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
        // A seam: the measurement becomes a `ui_updates` record once the performance store has that kind.
        "record": null,
        "limits": limits,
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
    fn session(tag: &str, flags: &[&str]) -> (Session, std::path::PathBuf, sim_android::testing::FakeEmulator) {
        let root = std::path::PathBuf::from("/tmp").join(format!("sa-uiupd-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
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
        let r = run(&mut s, json!({"app": "com.example.app", "duration_s": 0.01})).expect("ui_updates");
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
        // The source can be named, and the others are refused with what there is.
        assert!(run(&mut s, json!({"app": "com.example.app", "duration_s": 0.01, "source": "inspector"})).is_ok());
        let err = run(&mut s, json!({"app": "com.example.app", "source": "sampler"})).expect_err("unknown source");
        assert_eq!(err, "unknown source `sampler` for an Android device; its sources are: inspector");
        let err = run(&mut s, json!({"app": "com.example.app", "source": "instruments"})).expect_err("an iOS source");
        assert!(err.starts_with("source `instruments` is xctrace's SwiftUI template, for iOS devices"), "{err}");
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
        assert!(r["skips"].is_u64() && r["exact"] == json!(true) && r["record"].is_null());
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
        assert_eq!(err, format!("mapping {}: mapping line 1: `hello`: not a class line", missing.display()));
        std::fs::write(&missing, "a.B -> c:\n").expect("no composer");
        let err = run(&mut s, json!({"app": "com.example.app", "mapping": missing.to_string_lossy()})).expect_err("no composer");
        assert!(err.starts_with("the mapping file has no Compose composer"), "{err}");
        assert_eq!(calls(), before, "no adb call for a bad mapping");
        std::fs::remove_dir_all(&root).ok();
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
        assert_eq!(window(&json!({})), Ok(Duration::from_secs(5)));
        assert_eq!(window(&json!({"duration_s": 0.5})), Ok(Duration::from_millis(500)));
        assert_eq!(window(&json!({"duration_s": 300})), Ok(Duration::from_secs(300)));
        for bad in [json!(0), json!(-1), json!(301), json!("5")] {
            assert!(window(&json!({"duration_s": bad})).is_err(), "{bad}");
        }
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
}
