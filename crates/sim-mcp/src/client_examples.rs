//! An example reply for each method (#5971), and the file the clients check replies with: each method's output
//! schema and example, and the shared types, in `clients/go/schema/schemas.json` and
//! `clients/python/src/simee/schemas.json` (one package can't read the other's).
//!
//! The common methods' examples are written here by hand ([`WRITTEN`]). Every other is made from the
//! schema: one value for every key it names, by the key's name and type, so a new method needs nothing. Such an
//! example shows each key a reply can have; a real one has those that apply. Nothing in one is from a real
//! host or device.
use serde_json::{Map, Value, json};
use sim_api::{METHODS, mismatch, output_schema};

use crate::client_types::Types;

/// The replies a reader looks at first, as a server sends them: without the keys that exclude each
/// other (a session's `reset_error` beside `clean`).
const WRITTEN: &[(&str, &str)] = &[
    (
        "identity",
        r#"{"version": "0.7.0", "build": "0.7.0+0123456789abcdef", "table_hash": "fedcba9876543210", "exe": "macho-uuid:00112233445566778899aabbccddeeff",
            "env": "0011223344556677", "app": "simee", "state_dir": null, "directories": [{"name": "state", "path": "/work/simee/state", "set_by": "SIMEE_STATE_DIR"}]}"#,
    ),
    (
        "devices",
        r#"[{"udid": "Pixel_9", "name": "Pixel 9", "state": "Booted", "runtime_id": "android-36", "device_type_id": "pixel_9", "available": true,
             "platform": "android", "form_factor": "phone", "sub_platform": "android", "runner": "simee", "lease": null},
            {"udid": "00000000-0000-0000-0000-000000000001", "name": "iPhone 17", "state": "Shutdown", "runtime_id": "com.apple.CoreSimulator.SimRuntime.iOS-27-0",
             "device_type_id": "com.apple.CoreSimulator.SimDeviceType.iPhone-17", "available": true, "platform": "ios", "form_factor": "phone",
             "sub_platform": "ios", "runner": null}]"#,
    ),
    ("boot", r#"{"device": "Pixel_9", "boot_s": 7.25, "was_booted": false, "settled": true, "settle_s": 1.5, "cpu_pct": 12.5}"#),
    ("tap", r#"{"backend_used": "native"}"#),
    ("launch", r#"{"pid": 4242, "activity": "com.example.app/.MainActivity", "backend_used": "native"}"#),
    ("logs", r#"["12-01 09:30:00.000  4242  4242 I Example: started"]"#),
    ("screenshot", r#"{"width": 1080, "height": 2424, "captured_ns": 120000000000, "png": "iVBORw0KGgo=", "backend_used": "native"}"#),
    (
        "observe",
        r##"{"wire": 1, "frame": "full", "platform": "android", "device": "Pixel_9", "epoch": "e1", "seq": 3, "captured_ns": 120000000000,
            "device_uptime_ms": 120000, "source": "accessibility", "read_ms": 14, "displays": [{"id": 0, "width": 1080, "height": 2424, "scale": 2.625, "rotation": 0}],
            "focus": null, "primary_window": {"window": 7, "app": "com.example.app"}, "a11y_focus": null, "foreground_activity": "com.example.app/.MainActivity",
            "windows": [{"id": 7, "kind": "app", "app": "com.example.app", "bounds": {"x": 0, "y": 0, "width": 1080, "height": 2424}, "display": 0, "layer": 1,
                "active": true, "focused": true, "hash": "0011223344556677", "root": {"key": "0", "bounds": {"x": 0, "y": 0, "width": 1080, "height": 2424}, "children": []}}],
            "backend_used": "native"}"##,
    ),
    (
        "farm_status",
        r#"{"ceiling": 6, "limits": [{"scope": "all", "used": 1, "limit": 6, "remaining": 5}], "running": 1,
            "devices": [{"id": "Pixel_9", "name": "Pixel 9", "platform": "android", "form_factor": "phone", "kind": "emu", "cpu_pct": {"1s": 12.5, "1m": null},
                "footprint_bytes": 2147483648, "vcpus": 4}],
            "queue": [{"position": 1, "pid": 4242, "method": "boot", "subject": "1 Android phone", "devices": ["Pixel_9a"], "state": "waiting", "waited_s": 2.5}],
            "headroom": [{"platform": "android", "form_factor": "phone", "admissible": 5, "booted": 1, "held": 1, "reusable": 0, "verdict": "admit", "reasons": []}],
            "dir": "/work/simee/farm", "recordings": null, "sleep_hold": {"setting": "auto", "held": true, "since": 1764579600, "pid": 4242}}"#,
    ),
    (
        "session_open",
        r#"{"session": "ses_1", "state": "open", "device": "Pixel_9", "platform": "android", "owner": "nightly", "admission": "reuse",
            "requirement": {"platform": "android", "form_factor": "phone", "os": {"api_level_min": 35}}, "lease": {"owner": "session:ses_1"},
            "liveness": {"one_shot": false, "idle_s": 120, "heartbeat_s": 2, "owner_gone_s": 10},
            "receipt": {"session": "ses_1", "profile": "android/phone", "owner": "nightly", "acquisition": {"admission": "reuse", "verdict": "admit", "outcome": "ready",
                "started_at_ms": 1764579600000, "completed_at_ms": 1764579600850, "ready_ms": 700, "total_ms": 850}}}"#,
    ),
    (
        "session_close",
        r#"{"session": "ses_1", "state": "closed", "device": "Pixel_9", "platform": "android", "owner": "nightly", "admission": "reuse",
            "requirement": {"platform": "android"}, "lease": {"owner": "session:ses_1"}, "liveness": {"one_shot": false, "idle_s": 120, "heartbeat_s": 2, "owner_gone_s": 10},
            "receipt": {"session": "ses_1", "profile": "android/phone", "release": {"disposition": "baseline", "outcome": "fallback:baseline",
                "revert": {"reverted": 0, "diverged": 0, "revert_failed": 0}, "fallback_reason": "reset left the device unclean", "started_at_ms": 1764579700000,
                "completed_at_ms": 1764579701000, "total_ms": 1000}},
            "released": true, "reset": true, "clean": false, "close_reason": "closed", "reset_reason": "reset_incomplete",
            "reset_left": {"missing": ["com.example.removed"], "failed": []}, "uninstalled": ["com.example.app"], "cleared": [], "files_removed": null}"#,
    ),
];

/// The example of `method`, or `None` for one with no output schema.
fn example(method: &str) -> Option<Value> {
    if let Some((_, text)) = WRITTEN.iter().find(|(m, _)| *m == method) {
        return Some(serde_json::from_str(text).unwrap_or_else(|e| panic!("WRITTEN[{method}]: {e}")));
    }
    Some(sample(&output_schema(method)?, method))
}

/// A value of `schema` for a key named `name`.
fn sample(schema: &Value, name: &str) -> Value {
    if let Some(any) = schema["anyOf"].as_array() {
        // The first that isn't null: it shows more.
        let shown = any.iter().find(|a| a["type"] != "null").unwrap_or(&any[0]);
        return sample(shown, name);
    }
    if let Some(choices) = schema["enum"].as_array() {
        return choices.first().cloned().unwrap_or_default();
    }
    let kinds: Vec<&str> = match &schema["type"] {
        Value::Array(kinds) => kinds.iter().filter_map(Value::as_str).collect(),
        kind => kind.as_str().into_iter().collect(),
    };
    match kinds.iter().find(|k| **k != "null").or(kinds.first()).copied() {
        Some("null") | None => Value::Null,
        Some("boolean") => json!(true),
        Some("integer") => json!(integer(name)),
        // A fraction, so that a reader who takes it for an integer finds out here.
        Some("number") => json!(1.5),
        Some("string") => json!(text(name)),
        Some("array") => json!([sample(&schema["items"], name)]),
        Some("object") => {
            let named = schema["properties"].as_object().into_iter().flatten().map(|(key, of)| (key.clone(), sample(of, key)));
            let mut object: Map<String, Value> = named.collect();
            if schema["additionalProperties"].is_object() {
                object.insert("example".into(), sample(&schema["additionalProperties"], name));
            }
            Value::Object(object)
        }
        Some(other) => panic!("`{name}` is of type `{other}`, which has no sample: add one to client_examples.rs"),
    }
}

fn integer(name: &str) -> i64 {
    let ends = |suffix: &str| name.ends_with(suffix);
    match name {
        "pid" | "ppid" | "pids" => 4242,
        "api" | "api_level" | "target_sdk" => 36,
        "min_sdk" => 26,
        _ if ends("port") => 5554,
        _ if ends("at_ms") || ends("unix_ms") => 1_764_579_600_000,
        _ if ends("_unix") || ends("epoch_s") || ["at", "since", "created", "expires", "time"].contains(&name) => 1_764_579_600,
        _ if ends("_ns") => 120_000_000_000,
        _ if ends("_ms") => 250,
        _ if ends("_s") => 60,
        _ if ends("bytes") => 1_048_576,
        _ => 1,
    }
}

fn text(name: &str) -> String {
    let ends = |suffix: &str| name.ends_with(suffix);
    match name {
        "device" | "udid" | "avd" => "Pixel_9".into(),
        "serial" => "emulator-5554".into(),
        "platform" => "android".into(),
        "form_factor" => "phone".into(),
        "backend_used" | "backend" => "native".into(),
        "bundle_id" | "package" | "app" => "com.example.app".into(),
        "session" => "ses_1".into(),
        "owner" => "session:ses_1".into(),
        "version" | "version_name" | "release" => "1.2.3".into(),
        "png" => "iVBORw0KGgo=".into(),
        "host" => "example.com".into(),
        _ if ends("url") => "https://example.com/".into(),
        _ if ends("path") || ends("dir") || ends("file") || ends("_to") => format!("/work/simee/{name}"),
        _ if ends("_at") || ends("_since") || ends("timestamp") => "2026-12-01T09:00:00Z".into(),
        _ if ends("hash") || ends("sha256") => "0123456789abcdef".into(),
        // The key says what the text is.
        _ => name.replace('_', " "),
    }
}

/// What a reply of `method` is checked against: its output schema, and the answer of a call that unparked its device.
fn reply_schema(method: &str) -> Option<Value> {
    Some(sim_api::with_unparked(method, sim_api::output_schema_with_refs(method)?))
}

/// `schemas.json`: `defs`, and each method's `output_schema` and `example`, a method a line, so two changes to
/// the table conflict only where they change the same method.
pub(crate) fn schemas_json(types: &Types) -> String {
    let line = |(name, value): (&str, Value)| format!("    {}: {value}", json!(name));
    let defs: Vec<String> = types.defs.iter().map(|(name, schema)| line((name.as_str(), schema.clone()))).collect();
    let methods = METHODS.iter().map(|(name, ..)| (*name, json!({"output_schema": reply_schema(name), "example": example(name)})));
    let methods: Vec<String> = methods.map(line).collect();
    format!("{{\n  \"defs\": {{\n{}\n  }},\n  \"methods\": {{\n{}\n  }}\n}}\n", defs.join(",\n"), methods.join(",\n"))
}

#[test]
fn every_method_has_an_example_that_fits_its_output_schema() {
    let mut wrong = Vec::new();
    for (name, ..) in METHODS {
        let (Some(schema), Some(example)) = (output_schema(name), example(name)) else {
            wrong.push(format!("`{name}` has no example: add a `(\"{name}\", \"<what it answers>\")` line to OUTPUTS in crates/sim-api/src/outputs.rs, which one is made from"));
            continue;
        };
        if let Some(why) = mismatch(&schema, &example) {
            let written = WRITTEN.iter().any(|(m, _)| m == name);
            let fix = if written {
                "change its reply in WRITTEN (crates/sim-mcp/src/client_examples.rs)"
            } else {
                "teach `sample` in client_examples.rs its schema"
            };
            wrong.push(format!("`{name}`'s example doesn't fit its output schema: {why}; {fix}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    for (name, _) in WRITTEN {
        assert!(METHODS.iter().any(|(m, ..)| m == name), "WRITTEN has `{name}`, which is not a method any more: remove it");
    }
}

#[test]
fn every_method_that_can_unpark_its_device_may_say_only_that() {
    let unparked = json!({"unparked": true, "warning": "unparked, but the clock wasn't stepped"});
    let mut widened = Vec::new();
    for (name, ..) in METHODS {
        let plain = output_schema(name).expect(name);
        let checked = sim_api::with_unparked(name, plain.clone());
        if checked != plain {
            assert_eq!((mismatch(&checked, &Value::Null), mismatch(&checked, &unparked)), (None, None), "{name}");
            widened.push(*name);
        }
    }
    for name in ["touch", "kill", "write", "button"] {
        assert!(widened.contains(&name), "{name}: {widened:?}");
    }
    // One takes its device from no parameter, one never unparks, and two say it in their own schema.
    for name in ["identity", "park", "clipboard_set", "tap"] {
        assert!(!widened.contains(&name), "{name}");
    }
}

#[test]
fn the_schemas_file_is_json_with_a_line_per_method_and_every_type_it_names() {
    let text = schemas_json(&Types::read());
    let file: Value = serde_json::from_str(&text).expect("json");
    assert_eq!(file["methods"].as_object().map(Map::len), Some(METHODS.len()));
    let types = file["defs"].as_object().map_or(0, Map::len);
    assert_eq!(text.lines().count(), METHODS.len() + types + 6);
    for part in text.split("\"#/defs/").skip(1) {
        let name = part.split('"').next().unwrap_or_default();
        assert!(file["defs"][name].is_object(), "no shared type `{name}`");
    }
}
