//! Every method's failures carry a code of `sim_core::error_detail`'s table (#4279), driven through
//! the method table with calls that need no device.

use serde_json::{Value, json};
use sim_core::error_detail::{CODES, classify};

use crate::METHODS;
use crate::methods::call;
use crate::methods::tests::{dummy, short_android_session};

/// Methods that answer a call naming a device that doesn't exist, and why.
const ANSWERS_AN_UNKNOWN_DEVICE: &[(&str, &str)] = &[
    ("perf_series", HISTORY),
    ("perf_metrics", HISTORY),
    ("perf_records", HISTORY),
    ("perf_watch", HISTORY),
    ("device_incidents", HISTORY),
    ("perf_baselines", HISTORY),
    ("sessions", HISTORY),
    ("mem_artifacts", HISTORY),
    ("recordings", HISTORY),
    ("record_status", HISTORY),
    ("plan_runs", HISTORY),
    ("record_stop", "stopping what doesn't run is `already`, also once the device is deleted"),
];
const HISTORY: &str = "filters what is kept on disk, which outlives its device";

/// What a method needs beside its required parameters to act on its `device`.
const ACTS_WITH: &[(&str, &str, bool)] = &[("scene_set", "flip", true)];

/// Why `result`, of a call that has to fail, isn't a failure a client can act on.
fn uncoded(result: Result<Value, String>) -> Option<String> {
    match result {
        Ok(v) => Some(format!("worked: {}", v.to_string().chars().take(120).collect::<String>())),
        Err(e) if classify(&e).code == "failed" => Some(format!("no code: {e}")),
        Err(_) => None,
    }
}

#[test]
fn every_methods_failure_has_a_code() {
    let (mut s, _root) = short_android_session("codes");
    s.fake_simulators = Some(Vec::new());
    let mut wrong = Vec::new();
    for (method, ..) in METHODS {
        let error = call(&mut s, method, &json!({"no_such_parameter": 1})).expect_err("a parameter it doesn't take");
        assert_eq!(classify(&error).code, "bad_request", "{method}: {error}");

        let schema = crate::input_schema(method).expect("a schema");
        let required: Vec<&str> = schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let mut params = json!({});
        for name in &required {
            params[*name] = dummy(&schema["properties"][*name]);
        }
        let takes_device = schema["properties"].get("device").is_some();
        if takes_device {
            params["device"] = json!("no-such-device");
        }
        for (_, name, value) in ACTS_WITH.iter().filter(|(m, ..)| m == method) {
            params[*name] = json!(value);
        }
        for name in required.iter().filter(|n| **n != "device") {
            let mut without = params.clone();
            without.as_object_mut().expect("an object").remove(*name);
            if let Some(why) = uncoded(call(&mut s, method, &without)) {
                wrong.push(format!("{method} without `{name}` {why}"));
            }
        }
        if takes_device {
            let why = uncoded(call(&mut s, method, &params));
            let listed = ANSWERS_AN_UNKNOWN_DEVICE.iter().any(|(m, _)| m == method);
            match why {
                Some(why) if !listed => wrong.push(format!("{method} on an unknown device {why}")),
                None if listed => wrong.push(format!("{method} refuses an unknown device: take it off ANSWERS_AN_UNKNOWN_DEVICE")),
                _ => {}
            }
        }
    }
    assert!(wrong.is_empty(), "{} calls failed without a code:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn help_lists_the_codes_when_asked_and_the_methods_otherwise() {
    let mut s = crate::methods::Session::default();
    let codes = call(&mut s, "help", &json!({"errors": true})).expect("the table");
    assert_eq!(codes.as_array().map(Vec::len), Some(CODES.len()));
    let row = codes.as_array().and_then(|c| c.iter().find(|r| r["code"] == "not_ready")).expect("a row");
    assert_eq!((&row["class"], &row["retryable"], &row["same_device"]), (&json!("device"), &json!(true), &json!(false)));
    for p in [json!({}), json!({"errors": false})] {
        assert_eq!(call(&mut s, "help", &p).expect("methods").as_array().map(Vec::len), Some(METHODS.len()), "{p}");
    }
}
