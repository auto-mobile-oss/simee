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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intent::Intent;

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
