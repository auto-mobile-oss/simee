//! `launch` on Android with a named activity, typed `extras`, `flags`, a `user`, `wait_foreground`
//! and a `backend` (#2439). The request becomes the parameters of an `intent` start
//! ([`crate::intent::Intent::parse`] checks and quotes every value), so `launch` and `intent` build
//! one `am start` command, or one agent request on the native path.

use serde_json::{Value, json};

/// The `launch` parameters that ask for more than the package's launcher activity.
/// `backend` is among them: a launch that picks a path runs as an intent, the start both paths have.
pub const INTENT_KEYS: [&str; 6] = ["activity", "wait_foreground", "extras", "flags", "user", "backend"];

/// The `launch` parameters that pass to the intent as they are ([`crate::intent::Intent::parse`]
/// reads them as `intent` does).
pub const PASSED: [&str; 3] = ["extras", "flags", "user"];

/// Whether `p` asks for anything in [`INTENT_KEYS`] (a null is not asking).
pub fn wants_intent(p: &Value) -> bool {
    INTENT_KEYS.iter().any(|k| p.get(k).is_some_and(|v| !v.is_null()))
}

/// The `activity` parameter, when given: a string.
pub fn activity(p: &Value) -> Result<Option<&str>, String> {
    match p.get("activity") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(other) => Err(format!("`activity` must be a string, not {other}")),
    }
}

/// `wait_foreground`: whether to wait until the app is the one in front. Default false.
pub fn wait_foreground(p: &Value) -> Result<bool, String> {
    match p.get("wait_foreground") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(other) => Err(format!("`wait_foreground` must be true or false, not {other}")),
    }
}

/// `activity` of `package` as `package/class`: a full component (its package must be `package`),
/// a class with a package (`com.example.app.Main`), or a short name (`.Main`, `Main`).
pub fn component(package: &str, activity: &str) -> Result<String, String> {
    let activity = activity.trim();
    if let Some((pkg, class)) = activity.split_once('/') {
        if pkg != package {
            return Err(format!(
                "`activity` {activity} is in {pkg}, not {package}: `launch` starts an activity of `bundle_id` (`intent` starts any)"
            ));
        }
        return component(package, class);
    }
    let class = match activity {
        "" | "." => return Err("`activity` is empty: name a class (`.MainActivity`) or leave it out for the launcher activity".into()),
        a if a.starts_with('.') => a.to_owned(),
        a if a.contains('.') => a.to_owned(),
        a => format!(".{a}"),
    };
    Ok(format!("{package}/{class}"))
}

/// The `intent` parameters of a launch of `component`: the launcher intent, with `wait` so `am
/// start -W` reports the start, and `p`'s [`PASSED`] parameters (a null is left out).
pub fn intent_params(component: &str, p: &Value) -> Value {
    let mut v = json!({
        "action": "android.intent.action.MAIN",
        "categories": ["android.intent.category.LAUNCHER"],
        "component": component,
        "wait": true,
    });
    for key in PASSED {
        if let Some(given) = p.get(key).filter(|g| !g.is_null()) {
            v[key] = given.clone();
        }
    }
    v
}

/// Why `package` crashed, from the lines of Android's crash log (`logcat -b crash -v raw`): the last
/// Java exception (`Process: <package>, PID: n`, then the exception) or native signal (`>>> <package>
/// <<<`, then `signal 11 (SIGSEGV), …`) of any of its processes.
pub fn crash_of(log: &str, package: &str) -> Option<String> {
    let ours = |process: &str| process.strip_prefix(package).is_some_and(|rest| rest.is_empty() || rest.starts_with(':'));
    let lines: Vec<&str> = log.lines().map(str::trim).collect();
    lines.iter().enumerate().rev().find_map(|(i, line)| {
        let java = line.strip_prefix("Process: ").and_then(|l| l.split(',').next()).is_some_and(ours);
        let native = line.split_once(">>> ").and_then(|(_, l)| l.split_once(" <<<")).is_some_and(|(p, _)| ours(p));
        let mut after = lines[i + 1..].iter();
        match (java, native) {
            (true, _) => after.next().map(|l| (*l).to_owned()),
            (_, true) => after.take(6).find(|l| l.starts_with("signal ")).map(|l| (*l).to_owned()),
            _ => None,
        }
        .filter(|l| !l.is_empty())
    })
}

/// How long an iOS `launch` watches the new process by default (#4203): an app that dies in its
/// first moments (a missing scene configuration) is reported, not given a pid.
pub const DEFAULT_WAIT_ALIVE_MS: u64 = 100;

/// The longest `wait_alive_ms`.
pub const MAX_WAIT_ALIVE_MS: u64 = 30_000;

/// How often the process is probed during the window.
pub const ALIVE_STEP_MS: u64 = 25;

/// `wait_alive_ms`: how long to watch a launched process (0 turns the check off).
pub fn wait_alive_ms(p: &Value) -> Result<u64, String> {
    match p.get("wait_alive_ms") {
        None | Some(Value::Null) => Ok(DEFAULT_WAIT_ALIVE_MS),
        Some(v) => match v.as_u64() {
            Some(ms) if ms <= MAX_WAIT_ALIVE_MS => Ok(ms),
            _ => Err(format!("`wait_alive_ms` must be a whole number of milliseconds, 0 to {MAX_WAIT_ALIVE_MS}, not {v}")),
        },
    }
}

/// Watches a launched process for `window_ms`: `alive` is asked about it at once and then every
/// [`ALIVE_STEP_MS`] (`pause` waits that long). `Some(ms)` is how long after the launch it was
/// first found gone, `None` that it lived through the window.
pub fn watch_alive(window_ms: u64, mut alive: impl FnMut() -> bool, mut pause: impl FnMut(u64)) -> Option<u64> {
    let mut waited = 0;
    loop {
        if !alive() {
            return Some(waited);
        }
        if waited >= window_ms {
            return None;
        }
        let step = ALIVE_STEP_MS.min(window_ms - waited);
        pause(step);
        waited += step;
    }
}

/// The error for an app that exited `after_ms` after launch.
pub fn exited_message(bundle_id: &str, pid: i32, after_ms: u64) -> String {
    format!(
        "`{bundle_id}` (pid {pid}) exited {after_ms} ms after it launched: it died at startup (a crash, or a missing scene \
         configuration); read `logs` and `crash_reports` for why, or pass `wait_alive_ms: 0` to skip this check"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intent::Intent;

    #[test]
    fn the_crash_log_names_the_apps_last_crash() {
        let java = "FATAL EXCEPTION: main\nProcess: com.example.app, PID: 9\njava.lang.IllegalStateException: no key\n\tat a.b(C.java:1)\n";
        assert_eq!(crash_of(java, "com.example.app").as_deref(), Some("java.lang.IllegalStateException: no key"));
        assert_eq!(crash_of(java, "com.example"), None);
        let native = "*** *** ***\nCmdline: com.example.app:ui\npid: 9, tid: 9, name: ple.app:ui  >>> com.example.app:ui <<<\nuid: 10123\n\
                      signal 11 (SIGSEGV), code 1 (SEGV_MAPERR), fault addr 0x0\n";
        assert_eq!(
            crash_of(&format!("{java}{native}"), "com.example.app").as_deref(),
            Some("signal 11 (SIGSEGV), code 1 (SEGV_MAPERR), fault addr 0x0")
        );
        assert_eq!(crash_of("Process: com.example.app, PID: 9\n", "com.example.app"), None);
        assert_eq!(crash_of("", "com.example.app"), None);
    }

    #[test]
    fn wait_alive_reads_milliseconds() {
        assert_eq!(wait_alive_ms(&json!({})), Ok(DEFAULT_WAIT_ALIVE_MS));
        assert_eq!(wait_alive_ms(&json!({"wait_alive_ms": null})), Ok(DEFAULT_WAIT_ALIVE_MS));
        assert_eq!(wait_alive_ms(&json!({"wait_alive_ms": 0})), Ok(0));
        assert_eq!(wait_alive_ms(&json!({"wait_alive_ms": 30000})), Ok(30_000));
        for bad in [json!(-1), json!(30001), json!("x"), json!(1.5)] {
            assert!(wait_alive_ms(&json!({"wait_alive_ms": bad})).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_process_that_dies_is_reported_with_when() {
        let mut probes = 0;
        let mut slept = 0;
        let died = watch_alive(
            500,
            || {
                probes += 1;
                probes <= 3
            },
            |ms| slept += ms,
        );
        assert_eq!(died, Some(75));
        assert_eq!(slept, 75);
        // Dead at the first look: no wait.
        assert_eq!(watch_alive(500, || false, |_| panic!("no pause")), Some(0));
    }

    #[test]
    fn a_process_that_lives_through_the_window_is_alive() {
        let mut slept = 0;
        assert_eq!(watch_alive(110, || true, |ms| slept += ms), None);
        assert_eq!(slept, 110, "the last step is cut to the window");
        // No window: one look.
        assert_eq!(watch_alive(0, || true, |_| panic!("no pause")), None);
    }

    #[test]
    fn the_exit_message_names_the_app_pid_and_time() {
        let m = exited_message("com.example.app", 42, 75);
        assert!(m.contains("`com.example.app` (pid 42) exited 75 ms"), "{m}");
        assert!(m.contains("wait_alive_ms: 0"), "{m}");
    }

    #[test]
    fn components_resolve_against_the_package() {
        for (given, want) in [
            (".Main", "com.example.app/.Main"),
            ("Main", "com.example.app/.Main"),
            ("com.example.app.ui.Main", "com.example.app/com.example.app.ui.Main"),
            ("com.example.app/.Main", "com.example.app/.Main"),
            ("com.example.app/com.example.app.Main", "com.example.app/com.example.app.Main"),
            (" .Main ", "com.example.app/.Main"),
        ] {
            assert_eq!(component("com.example.app", given).as_deref(), Ok(want), "{given}");
        }
        assert!(component("com.example.app", "com.other/.Main").expect_err("refused").contains("not com.example.app"));
        assert!(component("com.example.app", "").is_err());
        assert!(component("com.example.app", ".").is_err());
    }

    #[test]
    fn only_intent_parameters_ask_for_an_intent() {
        assert!(!wants_intent(&json!({"bundle_id": "a.b", "restart": true, "extras": null, "backend": null})));
        for key in INTENT_KEYS {
            assert!(wants_intent(&json!({key: "x"})), "{key}");
        }
        for key in ["extras", "flags", "user", "backend"] {
            assert!(INTENT_KEYS.contains(&key), "{key} asks for an intent");
        }
        assert_eq!(activity(&json!({"activity": 3})).expect_err("refused"), "`activity` must be a string, not 3");
        assert_eq!(
            wait_foreground(&json!({"wait_foreground": "yes"})).expect_err("refused"),
            "`wait_foreground` must be true or false, not \"yes\""
        );
        assert_eq!(wait_foreground(&json!({})), Ok(false));
    }

    #[test]
    fn a_launch_builds_the_launcher_start_of_the_component() {
        let intent = Intent::parse(&intent_params("com.example.app/.Main", &json!({"activity": ".Main"}))).expect("parses");
        assert_eq!(
            intent.argv().join(" "),
            "am start -W -a android.intent.action.MAIN -c android.intent.category.LAUNCHER -n com.example.app/.Main"
        );
    }

    #[test]
    fn extras_flags_and_a_user_go_into_the_start() {
        let p = json!({"bundle_id": "com.android.settings", "extras": {"s": "it's", "n": 3, "b": true},
            "flags": ["FLAG_ACTIVITY_CLEAR_TOP"], "user": 0, "restart": false, "backend": "stock"});
        let intent = Intent::parse(&intent_params("com.android.settings/.wifi.WifiSettings", &p)).expect("parses");
        assert_eq!(
            intent.argv().join(" "),
            "am start -W -a android.intent.action.MAIN -c android.intent.category.LAUNCHER \
             -n com.android.settings/.wifi.WifiSettings --ez b true --ei n 3 --es s it's -f 67108864 --user 0"
        );
        assert!(intent.command().contains("--es 's' 'it'\\''s'"), "{}", intent.command());
        // The agent gets the same fields.
        let r = intent.agent_request();
        assert_eq!((&r["flags"], &r["user"], &r["wait"]), (&json!(0x0400_0000), &json!(0), &json!(true)), "{r}");
        // Nulls are left out; a bad extra or flag is the intent's error.
        let bare = intent_params("a.b/.C", &json!({"extras": null, "flags": null, "user": null}));
        assert_eq!((bare.get("extras"), bare.get("flags"), bare.get("user")), (None, None, None));
        assert!(Intent::parse(&intent_params("a.b/.C", &json!({"flags": ["NOT_A_FLAG"]}))).is_err());
        assert!(Intent::parse(&intent_params("a.b/.C", &json!({"extras": [1]}))).is_err());
    }

    #[test]
    fn a_component_that_would_reach_the_shell_is_refused() {
        assert!(Intent::parse(&intent_params("com.example.app/.Ma in", &json!({}))).is_err());
        assert!(Intent::parse(&intent_params("com.example.app/.Main'; reboot", &json!({}))).is_err());
    }
}
