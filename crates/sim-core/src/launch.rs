//! `launch` on Android with an intent's parts (#2439): the launcher activity or a named one of the
//! package, typed `extras`, `flags`, a `user` and `wait_foreground`. The request becomes the
//! parameters of an `intent` start ([`crate::intent::Intent::parse`] checks and quotes every
//! value), so `launch` and `intent` build one `am start` command.

use serde_json::{Value, json};

/// The `launch` parameters that ask for more than the package's launcher activity.
pub const INTENT_KEYS: [&str; 5] = ["activity", "extras", "flags", "user", "wait_foreground"];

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

/// The `intent` parameters of a launch of `component`: the launcher intent with `p`'s `extras`,
/// `flags` and `user`, and `wait` so `am start -W` reports the start.
pub fn intent_params(p: &Value, component: &str) -> Value {
    let mut v = json!({
        "action": "android.intent.action.MAIN",
        "categories": ["android.intent.category.LAUNCHER"],
        "component": component,
        "wait": true,
    });
    for key in ["extras", "flags", "user"] {
        if let Some(x) = p.get(key).filter(|x| !x.is_null()) {
            v[key] = x.clone();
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
        assert!(!wants_intent(&json!({"bundle_id": "a.b", "restart": true, "extras": null})));
        for key in INTENT_KEYS {
            assert!(wants_intent(&json!({key: "x"})), "{key}");
        }
        assert_eq!(activity(&json!({"activity": 3})).expect_err("refused"), "`activity` must be a string, not 3");
        assert_eq!(
            wait_foreground(&json!({"wait_foreground": "yes"})).expect_err("refused"),
            "`wait_foreground` must be true or false, not \"yes\""
        );
        assert_eq!(wait_foreground(&json!({})), Ok(false));
    }

    #[test]
    fn a_launch_builds_the_launcher_start_with_its_extras_flags_and_user() {
        let p = json!({"extras": {"mode": "debug", "n": 3, "flag": {"type": "bool", "value": true}}, "flags": ["FLAG_ACTIVITY_CLEAR_TOP"], "user": 10});
        let intent = Intent::parse(&intent_params(&p, "com.example.app/.Main")).expect("parses");
        assert_eq!(
            intent.argv().join(" "),
            "am start -W -a android.intent.action.MAIN -c android.intent.category.LAUNCHER -n com.example.app/.Main \
             --ez flag true --es mode debug --ei n 3 -f 67108864 --user 10"
        );
    }

    #[test]
    fn values_that_reach_the_shell_are_quoted_or_refused() {
        let p = json!({"extras": {"q": "a'; reboot; '"}});
        let intent = Intent::parse(&intent_params(&p, "com.example.app/.Main")).expect("parses");
        assert!(intent.command().contains(&crate::intent::quote("a'; reboot; '")), "{}", intent.command());
        let bad = json!({"flags": ["NOT_A_FLAG"]});
        assert!(Intent::parse(&intent_params(&bad, "com.example.app/.Main")).is_err());
        assert!(Intent::parse(&intent_params(&json!({}), "com.example.app/.Ma in")).is_err());
    }
}
