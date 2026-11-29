//! `ui_updates` on Android, source `trace`: a running Compose app's recomposition passes, per-frame
//! work and (when the app bundles `runtime-tracing`) per-composable counts over a window, from the
//! Compose runtime's own trace sections in a Perfetto capture (#721,
//! docs/research/compose-trace.md). Nothing is added to the app.
//!
//! The result is the shape the UI-update sources share (`sim_core::ui_updates::UiUpdates`: #721 to
//! #724), built here as JSON until those types are on main. A field this source can't fill is
//! `null` and `limits` says why.
//!
//! Not done here, waiting on that shared work: the method's row in `METHODS`, the catalog, the
//! schema, MCP's long-running list and the CLI subcommand, and the capture kept as a `ui_updates`
//! record in the performance store (`record` is `null`; [`sim_android::compose_trace::Captured`]
//! carries the trace for it).

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use sim_android::compose_trace::Request;
use sim_android::{Android, Device};
use sim_core::compose_trace::Summary;

use crate::params::{need_str, opt_u64, str_param};

/// The methods this module answers.
pub(crate) const METHODS: &[&str] = &["ui_updates"];

/// This source's name in `source`.
const SOURCE: &str = "trace";
/// The window when `duration_s` isn't given, and the longest one: the capture's buffer is sized
/// for 128 s of an app recomposing every frame (`sim_core::compose_trace::config`).
const DEFAULT_SECONDS: f64 = 5.0;
const MAX_SECONDS: f64 = 120.0;
/// The nodes kept when `top` isn't given.
const DEFAULT_TOP: u64 = 50;
/// Names `libtracing_perfetto.so` (or the `jni` directory of `tracing-perfetto-binary`) for an
/// app that bundles Compose up to 1.12's runtime-tracing without it.
const TRACING_LIB_VAR: &str = "SIMEE_TRACING_PERFETTO";

/// `ui_updates {device, app, source?, duration_s?, top?}` for the running device `d`.
pub(crate) fn call(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let app = need_str(p, "app")?;
    if let Some(source) = str_param(p, "source")
        && source != SOURCE
    {
        return Err(format!("ui_updates source `{source}` isn't available on Android devices (available: {SOURCE})"));
    }
    let seconds = match p.get("duration_s") {
        None | Some(Value::Null) => DEFAULT_SECONDS,
        Some(v) => v
            .as_f64()
            .filter(|s| *s > 0.0 && *s <= MAX_SECONDS)
            .ok_or_else(|| format!("`duration_s` is a number of seconds above 0, at most {MAX_SECONDS}"))?,
    };
    let top = opt_u64(p, "top").unwrap_or(DEFAULT_TOP) as usize;
    let tracing_lib = std::env::var_os(TRACING_LIB_VAR).filter(|v| !v.is_empty()).map(PathBuf::from);
    let request = Request { package: app, duration: Duration::from_secs_f64(seconds), top, tracing_lib: tracing_lib.as_deref() };
    let captured = d.adb(android)?.compose_trace(&request)?;
    Ok(result(app, &captured.summary))
}

/// Milliseconds to the microsecond: sums of nanoseconds otherwise print as `0.1655409999999998`.
fn ms(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

/// A summary as the shared result.
fn result(app: &str, s: &Summary) -> Value {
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
        "source": SOURCE,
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
        "record": null,
        "limits": s.limits,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use std::path::Path;

    use serde_json::json;
    use sim_android::testing::{FAKE_COMPOSE_ADB, FakeEmulator, fake_emulator, write_script};

    use super::*;

    /// A running AVD whose adb is the compose-trace fake (`sim_android::testing`), answering a
    /// capture with a recorded one from `sim-core/testdata/compose-trace`.
    struct Rig {
        root: PathBuf,
        android: Android,
        _emulator: FakeEmulator,
    }

    impl Rig {
        fn new(tag: &str, pid: u32, capture: &str) -> Rig {
            let root = PathBuf::from("/tmp").join(format!("sa-uiupd-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
            std::fs::create_dir_all(&image).expect("image dir");
            std::fs::write(image.join("system.img"), b"s").expect("system.img");
            std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
            let mut android = Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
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
            let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sim-core/testdata/compose-trace");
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

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn a_capture_becomes_the_shared_result_with_null_where_the_trace_says_nothing() {
        let rig = Rig::new("plain", 14293, "sections-release-compose-1.13-api36.pftrace");
        let got = rig.ui_updates(json!({"app": "dev.simee.composesample.plain", "duration_s": 4})).expect("ui_updates");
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
            ("record", Value::Null),
        ] {
            assert_eq!(got[key], want, "{key}");
        }
        assert_eq!(got["update_ms"], json!(4.152), "to the microsecond");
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
    ///   cargo test -p simee-api --lib ui_updates_on_a_device -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "needs a running AVD and a running Compose app: SIMEE_UI_UPDATES_AVD, SIMEE_UI_UPDATES_APP"]
    fn ui_updates_on_a_device() {
        let (Ok(avd), Ok(app)) = (std::env::var("SIMEE_UI_UPDATES_AVD"), std::env::var("SIMEE_UI_UPDATES_APP")) else {
            eprintln!("skipped: SIMEE_UI_UPDATES_AVD and SIMEE_UI_UPDATES_APP aren't set");
            return;
        };
        let seconds: f64 = std::env::var("SIMEE_UI_UPDATES_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(3.0);
        let mut s = crate::Session::default();
        let p = json!({"app": app, "duration_s": seconds, "top": 5});
        let got = crate::android::call(&mut s.android, "ui_updates", &p, &avd).expect("ui_updates");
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
            err(json!({"app": "com.example.app", "source": "inspector"})),
            "ui_updates source `inspector` isn't available on Android devices (available: trace)"
        );
        for bad in [json!(0), json!(-1), json!(121), json!("5")] {
            assert_eq!(
                err(json!({"app": "com.example.app", "duration_s": bad})),
                "`duration_s` is a number of seconds above 0, at most 120"
            );
        }
        assert!(!rig.root.join("sdk/platform-tools/adb.log").exists(), "adb wasn't run");
        // The device's own refusals come through as they are.
        std::fs::remove_file(rig.root.join("sdk/platform-tools/pid")).expect("pid");
        assert_eq!(err(json!({"app": "com.example.app"})), "com.example.app isn't running: launch it, then measure");
    }
}
