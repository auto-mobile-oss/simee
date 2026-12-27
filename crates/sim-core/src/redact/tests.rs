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
fn a_key_events_usage_is_masked_but_its_time_type_and_device_stay() {
    // The shape sim-api's `key` records: `{device, usage}` (iOS may add `set`).
    let row = json!({"t": 9, "track": "input", "type": "key", "args": {"device": "d", "usage": 11}});
    let out = redact_event_row(&row);
    assert_eq!(out["args"], json!({"device": "d", "usage": REDACTED}));
    assert_eq!((&out["t"], &out["type"]), (&json!(9), &json!("key")));
    // Text-like arguments go too, and other events keep a plain argument.
    let odd = redact_event_row(&json!({"type": "key", "args": {"device": "d", "usage": 4, "text": "h", "keys": [4, 5]}}));
    assert_eq!(odd["args"], json!({"device": "d", "usage": REDACTED, "text": REDACTED, "keys": REDACTED}));
    assert_eq!(redact_event_row(&json!({"type": "button", "args": {"name": "home"}}))["args"]["name"], "home");
}

#[test]
fn a_pin_typed_key_by_key_exports_nothing_readable() {
    // HID usages: 1 to 4 are 0x1e to 0x21, so the PIN 1234 is four `key` events.
    let pin = [0x1e, 0x1f, 0x20, 0x21];
    let exported: Vec<String> = pin
        .iter()
        .enumerate()
        .map(|(i, usage)| {
            let row = json!({"t": i * 100, "d": 15, "track": "input", "type": "key", "src": "mcp", "args": {"device": "d", "usage": usage}, "ok": true});
            redact_event_row(&row).to_string()
        })
        .collect();
    for (line, usage) in exported.iter().zip(pin) {
        assert!(!line.contains(&format!("\"usage\":{usage}")), "{line}");
        assert!(line.contains(r#""usage":"[redacted]""#), "{line}");
    }
    assert_eq!(exported.len(), 4, "every press stays a row, with its time");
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
    assert_eq!(RULES, 10);
}

#[test]
fn an_sms_body_and_console_commands_are_content_and_leave_as_a_size() {
    let sms = redact_event_row(
        &json!({"t": 1, "track": "device", "type": "sms", "args": {"device": "pixel", "from": "+15550100", "text": "code 482913"}}),
    );
    assert_eq!(sms["args"]["text"], "[redacted] (11 bytes)");
    assert_eq!(sms["args"]["from"], "+15550100", "who sent it stays");
    let console = redact_event_row(
        &json!({"t": 1, "track": "device", "type": "console", "args": {"commands": ["sms send 555 482913", "ping"], "device": "pixel"}}),
    );
    assert_eq!(console["args"]["commands"], "[redacted]");
    let one = redact("console", &json!({"command": "sms send 555 482913"}));
    assert_eq!(one["command"], "[redacted] (19 bytes)");
}

#[test]
fn clipboard_text_leaves_the_audit_row_as_a_size() {
    let args = json!({"device": "phone", "text": "hunter2"});
    let out = redact("clipboard_set", &args);
    assert_eq!(out["text"], "[redacted] (7 bytes)");
    assert_eq!(out["device"], "phone");
    assert!(!out.to_string().contains("hunter2"), "{out}");
}

#[test]
fn an_acts_set_text_leaves_the_audit_row_and_the_export_without_its_text() {
    let args = json!({"device": "d", "window": 3, "key": "k", "action": "set_text", "args": {"text": "s3cr3t-otp"},
        "expect": {"value": "old-otp"}});
    let out = redact("act", &args);
    assert_eq!(out["args"], REDACTED);
    assert_eq!(out["expect"], REDACTED);
    assert_eq!((&out["action"], &out["key"], &out["window"]), (&json!("set_text"), &json!("k"), &json!(3)), "where it went stays");
    let row = redact_event_row(&json!({"t": 1, "track": "input", "type": "act", "args": args}));
    assert!(!row.to_string().contains("s3cr3t") && !row.to_string().contains("old-otp"), "{row}");
}

#[test]
fn a_screen_lock_credential_and_the_old_one_leave_as_a_size() {
    let args = json!({"device": "pixel", "pin": "4821", "old": "hunter22"});
    let out = redact("screen_lock", &args);
    assert_eq!(out["pin"], "[redacted] (4 bytes)");
    assert_eq!(out["old"], "[redacted] (8 bytes)");
    assert_eq!(out["device"], "pixel");
    let pw = redact("screen_lock", &json!({"password": "s3cretpw"}));
    assert_eq!(pw["password"], "[redacted]");
    let row = redact_event_row(&json!({"t": 1, "track": "device", "type": "screen_lock", "args": args}));
    assert!(!row.to_string().contains("4821") && !row.to_string().contains("hunter22"), "screen_lock row kept a credential");
}

#[test]
fn a_wake_and_unlock_pin_leaves_as_a_size() {
    let args = json!({"device": "pixel", "pin": "4821"});
    let out = redact("wake_and_unlock", &args);
    assert_eq!(out["pin"], "[redacted] (4 bytes)");
    assert_eq!(out["device"], "pixel");
    let row = redact_event_row(&json!({"t": 1, "track": "device", "type": "wake_and_unlock", "args": args}));
    assert!(!row.to_string().contains("4821"), "the wake_and_unlock row kept the PIN: {row}");
}

#[test]
fn a_biometric_enroll_pin_leaves_as_a_size() {
    let args = json!({"device": "pixel", "action": "enroll", "pin": "4821", "finger_id": 2});
    let out = redact("biometric", &args);
    assert_eq!((&out["pin"], &out["action"], &out["finger_id"]), (&json!("[redacted] (4 bytes)"), &json!("enroll"), &json!(2)));
    let row = redact_event_row(&json!({"t": 1, "track": "device", "type": "biometric", "args": args}));
    assert!(!row.to_string().contains("4821"), "the biometric row kept the PIN: {row}");
}

#[test]
fn home_directories_leave_as_a_mark_whoever_they_belong_to() {
    let home = Home::new(Some("/Users/zelda/"), Some("zelda"));
    let cases = [
        ("/Users/zelda/Library/Developer/set", "~/Library/Developer/set"),
        ("set=/Users/zelda", "set=~"),
        ("/home/ci-runner/work/x.apk", "~/work/x.apk"),
        (r"C:\Users\zelda\AppData\simee", r"~\AppData\simee"),
        ("file:///Users/other.person/a b", "file://~/a b"),
        ("/var/folders/zelda/T", "/var/folders/~/T"),
        // A name that only starts like the user's stays, and so does a word that is one.
        ("/var/zeldas/x and zelda", "/var/zeldas/x and zelda"),
        ("/Users/", "/Users/"),
        ("nothing here", "nothing here"),
    ];
    for (text, want) in cases {
        assert_eq!(mask_home(text, &home), want, "{text}");
    }
    // A home outside any root is the host's own: masked whole.
    let odd = Home::new(Some("/opt/people/zelda"), None);
    assert_eq!(mask_home("/opt/people/zelda/x /opt/people/zeldas", &odd), "~/x /opt/people/zeldas");
    // The root and an empty home are no home.
    assert_eq!(mask_home("/x", &Home::new(Some("/"), Some(""))), "/x");
}

#[test]
fn a_rows_strings_and_keys_lose_the_home_but_keep_their_shape() {
    let home = Home::new(Some("/Users/zelda"), Some("zelda"));
    let mut v = json!({"set": "/Users/zelda/sets/a", "n": 3, "list": ["/home/zelda/x", "y"], "/Users/zelda/k": true});
    mask_home_in(&mut v, &home);
    assert_eq!(v, json!({"set": "~/sets/a", "n": 3, "list": ["~/x", "y"], "~/k": true}));
    assert!(!v.to_string().contains("zelda"));
}

#[test]
fn an_exported_rows_host_home_is_masked() {
    let Some(dir) = Home::host().dir.clone() else { return };
    let row = json!({"t": 1, "track": "app", "type": "install", "args": {"device": "d", "path": format!("{dir}/app.apk")}});
    let out = redact_event_row(&row);
    assert_eq!(out["args"]["path"], format!("{HOME_MARK}/app.apk"));
    let log = redact_log_row(&json!({"msg": format!("opened {dir}/x")}));
    assert_eq!(log["msg"], format!("opened {HOME_MARK}/x"));
}

#[test]
fn routes_and_urls_keep_their_home_segment_and_real_home_paths_are_masked() {
    let home = Home::new(Some("/home/dev"), Some("dev"));
    for kept in ["https://x.com/home/feed", "myapp://home/settings", "see https://x.com/Users/list"] {
        assert_eq!(mask_home(kept, &home), kept, "{kept}");
    }
    let mut v = json!({"route": "/home/feed", "deep_link": "/home/feed", "url": "myapp://home/settings", "path": "/home/alice/.android", "uri": "file:///Users/bob/page.html"});
    mask_home_in(&mut v, &home);
    assert_eq!(
        v,
        json!({"route": "/home/feed", "deep_link": "/home/feed", "url": "myapp://home/settings", "path": "~/.android", "uri": "file://~/page.html"}),
        "a file URL in a URL field is a path, another user's home included"
    );
    for (text, want) in [
        ("/home/alice/.android", "~/.android"),
        ("/Users/bob/Library/x", "~/Library/x"),
        ("C:\\Users\\carol\\AppData", "~\\AppData"),
        ("open /Users/bob/x", "open ~/x"),
        ("file:///Users/bob/x", "file://~/x"),
        ("disk:/Users/bob", "disk:~"),
    ] {
        assert_eq!(mask_home(text, &home), want, "{text}");
    }
    // The host's own home goes even from a route field.
    let mut v = json!({"url": "file:///home/dev/a"});
    mask_home_in(&mut v, &home);
    assert_eq!(v["url"], "file://~/a");
}

#[test]
fn text_a_person_typed_or_a_message_carries_never_reaches_the_log() {
    // A made-up secret in every parameter that carries typed text or a message's content (#4625).
    let secret = "hunter2-made-up";
    for (tool, field) in [
        ("settings", "value"),
        ("notification_post", "text"),
        ("notification_post", "title"),
        ("notification_post", "actions"),
        ("audio_synthesize", "text"),
        ("key", "usage"),
        ("key", "android_keycode"),
        ("content", "values"),
        ("content", "extras"),
        ("intent", "extras"),
        ("launch", "extras"),
        ("db_query", "params"),
        ("db_exec", "params"),
        ("network_release", "edit"),
        ("sdk_request", "payload"),
        ("plan_run", "params"),
        ("plan_suite", "params"),
        ("type", "text"),
    ] {
        let args = json!({"device": "d", field: {"k": secret}, "other": "kept"});
        for out in [redact(tool, &args), redact_content(tool, &args)] {
            assert!(!out.to_string().contains(secret), "{tool}.{field}: the log repeats typed text");
            assert_eq!(out["other"], "kept", "{tool}: the rest stays");
        }
        let text = json!({"device": "d", field: secret});
        assert!(!redact(tool, &text).to_string().contains(secret), "{tool}.{field}");
    }
}

#[test]
fn redact_content_keeps_the_rest_of_the_arguments_whole() {
    let long = "x".repeat(MAX_STRING + 10);
    let out = redact_content("type", &json!({"text": "abc", "note": long, "pw": "password=x"}));
    assert_eq!(out["text"], "[redacted] (3 bytes)");
    assert_eq!(
        (out["note"].as_str().map(str::len), out["pw"].as_str()),
        (Some(MAX_STRING + 10), Some("password=x")),
        "no cutting or scrubbing"
    );
}

#[test]
fn an_inline_plan_is_masked_and_a_plan_path_is_kept() {
    let inline = "name: t\nsteps:\n  - tool: inputText\n    text: hunter2-made-up\n";
    let out = redact("plan_run", &json!({"device": "d", "plan": inline}));
    assert!(!out.to_string().contains("hunter2"), "the audit repeats a typed step's text");
    assert_eq!(redact("plan_run", &json!({"plan": "/plans/login.yaml"}))["plan"], "/plans/login.yaml");
    assert_eq!(redact("plan_list", &json!({"plan": inline}))["plan"], json!(inline), "other methods are as they were");
}
