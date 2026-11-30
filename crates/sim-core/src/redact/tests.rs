use serde_json::json;

use super::*;

#[test]
fn an_event_rows_args_are_redacted_like_the_audit_log_writes_them() {
    let row = json!({"t": 5, "d": 7, "track": "input", "type": "type", "src": "mcp",
        "args": {"device": "d", "text": "hunter2", "password": "p"}, "ok": true});
    let out = redact_event_row(&row);
    assert_eq!(out["args"], redact("type", &row["args"]));
    assert_eq!(out["args"]["text"], "[redacted] (7 bytes)");
    assert_eq!(out["args"]["password"], REDACTED);
    for kept in ["t", "d", "track", "type", "src", "ok"] {
        assert_eq!(out[kept], row[kept], "{kept}");
    }
    assert!(!out.to_string().contains("hunter2"));
}

#[test]
fn a_key_events_names_are_masked_but_its_time_and_type_stay() {
    let row = json!({"t": 9, "track": "input", "type": "key", "args": {"key": "h", "keys": ["u", "n"], "repeat": 2}});
    let out = redact_event_row(&row);
    assert_eq!(out["args"], json!({"key": REDACTED, "keys": [REDACTED, REDACTED], "repeat": 2}));
    assert_eq!((&out["t"], &out["type"]), (&json!(9), &json!("key")));
    // Other events keep a key name that is a plain argument.
    assert_eq!(redact_event_row(&json!({"type": "button", "args": {"name": "home"}}))["args"]["name"], "home");
}

#[test]
fn rows_without_the_expected_shape_pass_through() {
    for row in [json!(null), json!("x"), json!({"t": 1}), json!({"type": "tap"}), json!({"type": "tap", "args": null})] {
        assert_eq!(redact_event_row(&row), row);
        assert_eq!(redact_log_row(&row), row);
    }
}

#[test]
fn a_log_rows_msg_is_scrubbed_and_the_rest_kept() {
    let row = json!({"t": 3, "src_t": 4, "lvl": "E", "tag": "Auth", "pid": 1, "msg": "login password=hunter2 for https://me:pw@h/x"});
    let out = redact_log_row(&row);
    assert_eq!(out["msg"], "login password=[redacted] for https://[redacted]@h/x");
    for kept in ["t", "src_t", "lvl", "tag", "pid"] {
        assert_eq!(out[kept], row[kept], "{kept}");
    }
    let quiet = json!({"msg": "nothing to see"});
    assert_eq!(redact_log_row(&quiet), quiet);
    let long = "x".repeat(1000);
    assert_eq!(redact_log_row(&json!({"msg": long}))["msg"], long.as_str(), "log lines are not cut");
}

#[test]
fn the_rules_version_is_pinned() {
    // Bump RULES with any change to the keys, words or content fields, then update this.
    assert_eq!(RULES, 1);
}
