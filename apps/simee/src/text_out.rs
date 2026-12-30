//! Text output for methods that answered JSON, and one-line summaries for methods that answer
//! nothing (#4204): `connectivity`, `display_profile`, `screen_lock` and `hit_test` print what they
//! read back as lines (`--json` keeps the result), and a silent method says what it did. Pure:
//! the caller makes the call and prints.

use serde_json::Value;

/// A value as a word: strings bare, `null` as `none`, anything else as JSON.
fn word(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "none".into(),
        other => other.to_string(),
    }
}

/// A radio's state: `on`, `off`, or `n/a` where the device has no such radio.
fn radio(v: &Value) -> &'static str {
    match v.as_bool() {
        Some(true) => "on",
        Some(false) => "off",
        None => "n/a",
    }
}

/// `connectivity`'s six toggles, one per line.
pub fn connectivity(r: &Value) -> String {
    [
        ("wifi", "wifi"),
        ("mobile data", "data"),
        ("bluetooth", "bluetooth"),
        ("nfc", "nfc"),
        ("airplane mode", "airplane"),
        ("location", "location"),
    ]
    .iter()
    .map(|(label, key)| format!("{label}: {}\n", radio(&r[*key])))
    .collect()
}

/// `display_profile`'s state: the cutout, the navigation bar, force dark and an OEM persona.
pub fn display_profile(r: &Value) -> String {
    let mut out = format!("cutout: {}\nnav mode: {}\nforce dark: {}\n", word(&r["cutout"]), word(&r["nav_mode"]), word(&r["force_dark"]));
    if let Some(oem) = r["oem"].as_str() {
        out.push_str(&format!("oem: {oem}\n"));
    }
    out
}

/// `screen_lock`'s state: which lock is in force. A credential is never in the result.
pub fn screen_lock(r: &Value) -> String {
    format!("lock: {}\n", word(&r["lock"]))
}

/// `hit_test`'s node: its window, role, name and box, or that nothing is there.
pub fn hit_test(r: &Value, x: f64, y: f64) -> String {
    if r["hit"] != Value::Bool(true) {
        return format!("no node at ({x}, {y})\n");
    }
    let node = &r["node"];
    let mut out = format!("window {}, node {} ({})\n", word(&r["window"]), word(&r["key"]), word(&node["role"]));
    for (label, key) in [("label", "label"), ("value", "value"), ("id", "identifier")] {
        if let Some(s) = node[key].as_str().filter(|s| !s.is_empty()) {
            out.push_str(&format!("{label}: {s}\n"));
        }
    }
    if let Some(b) = node["bounds"].as_object() {
        let n = |k: &str| b.get(k).map_or_else(|| "?".into(), word);
        out.push_str(&format!("bounds: {},{} {}x{}\n", n("x"), n("y"), n("width"), n("height")));
    }
    out
}

/// What a method that answered nothing did, from the parameters it was given; `None` for a method
/// with no summary of its own.
pub fn summary(method: &str, params: &Value) -> Option<String> {
    let s = |key: &str| params[key].as_str();
    let device = s("device").unwrap_or("the device");
    Some(match method {
        "kill" => {
            let target = s("bundle_id").map(str::to_owned).or_else(|| params["pid"].as_i64().map(|p| format!("pid {p}")))?;
            format!(
                "signaled {target} ({})",
                s("signal").map_or_else(|| params["signal"].as_i64().map_or("SIGTERM".into(), |n| n.to_string()), str::to_owned)
            )
        }
        "write" => format!("wrote {}", s("path")?),
        "rm" => format!("removed {}", s("path")?),
        "clear_container" => format!("cleared {}", s("path")?),
        "ca_debug" => format!("{} {}", s("option")?, if params["on"].as_bool()? { "on" } else { "off" }),
        "reset_keychain" => format!("reset the keychain on {device}"),
        "select" => {
            let count = params["count"].as_i64().unwrap_or(1);
            format!("selected {} ({count} step{})", s("extent").unwrap_or("all"), if count == 1 { "" } else { "s" })
        }
        "type" => format!("typed {} characters", s("text")?.chars().count()),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn connectivity_reads_as_lines_and_a_missing_radio_is_not_applicable() {
        let r =
            json!({"wifi": true, "data": false, "bluetooth": null, "nfc": true, "airplane": false, "location": true, "commands": ["x"]});
        assert_eq!(connectivity(&r), "wifi: on\nmobile data: off\nbluetooth: n/a\nnfc: on\nairplane mode: off\nlocation: on\n");
    }

    #[test]
    fn display_profile_and_screen_lock_read_as_lines() {
        let r = json!({"cutout": "hole", "nav_mode": "gesture", "force_dark": false, "oem": "samsung-oneui", "previous": {}});
        assert_eq!(display_profile(&r), "cutout: hole\nnav mode: gesture\nforce dark: false\noem: samsung-oneui\n");
        assert_eq!(display_profile(&json!({"cutout": null})), "cutout: none\nnav mode: none\nforce dark: none\n");
        assert_eq!(screen_lock(&json!({"lock": "pin", "commands": ["locksettings set-pin ***"]})), "lock: pin\n");
    }

    #[test]
    fn hit_test_names_the_node_or_says_none_is_there() {
        let hit = json!({"hit": true, "window": 3, "key": "w3/7", "seq": 1,
            "node": {"role": "button", "label": "Save", "bounds": {"x": 10, "y": 20, "width": 100, "height": 40}}});
        assert_eq!(hit_test(&hit, 12.0, 25.0), "window 3, node w3/7 (button)\nlabel: Save\nbounds: 10,20 100x40\n");
        assert_eq!(hit_test(&json!({"hit": false, "node": null}), 1.0, 2.5), "no node at (1, 2.5)\n");
    }

    #[test]
    fn a_silent_method_says_what_it_did() {
        let said = |m: &str, p: Value| summary(m, &p);
        assert_eq!(said("kill", json!({"pid": 42})).as_deref(), Some("signaled pid 42 (SIGTERM)"));
        assert_eq!(said("kill", json!({"bundle_id": "com.a", "signal": "STOP"})).as_deref(), Some("signaled com.a (STOP)"));
        assert_eq!(said("write", json!({"path": "/a/b"})).as_deref(), Some("wrote /a/b"));
        assert_eq!(said("rm", json!({"path": "/a/b"})).as_deref(), Some("removed /a/b"));
        assert_eq!(said("clear_container", json!({"path": "/a"})).as_deref(), Some("cleared /a"));
        assert_eq!(said("ca_debug", json!({"option": "blended", "on": true})).as_deref(), Some("blended on"));
        assert_eq!(said("reset_keychain", json!({"device": "iPhone"})).as_deref(), Some("reset the keychain on iPhone"));
        assert_eq!(said("select", json!({"extent": "word_left", "count": 2})).as_deref(), Some("selected word_left (2 steps)"));
        assert_eq!(said("select", json!({})).as_deref(), Some("selected all (1 step)"));
        assert_eq!(said("type", json!({"text": "h\u{e9}llo"})).as_deref(), Some("typed 5 characters"));
        // Neighbors keep what they print.
        assert_eq!(said("tap", json!({"x": 1})), None);
        assert_eq!(said("kill", json!({})), None, "no target, no claim");
    }
}
