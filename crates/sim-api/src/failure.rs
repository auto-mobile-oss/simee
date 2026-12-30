//! The result envelope's two additions (#4119): `failure`, and the opt-in recording note.
//!
//! **`failure: "<reason>"`** is on a result whose call worked but whose goal wasn't met: a wait
//! that timed out, a plan that didn't pass, a screen that doesn't match. [`of`] reads it from what
//! the method reports, in one table ([`RULES`]), so a method adds a row, not a field of its own.
//! Every existing field stays as it was. An empty list is an answer, not a failure, and carries
//! none; a call that errors has no result, so no `failure` either. The CLI exits nonzero on it
//! and MCP's result carries it as a field.
//!
//! **`recording_hint: true`** (off by default; a parameter any call may carry) adds
//! `recording: {id, elapsed_ms}` to a result of a call on a device that this process is
//! recording, so an agent remembers to stop it. [`RECORDING_HINT`] names it.

use serde_json::{Value, json};

/// The parameter that asks for the recording note. Taken off before the method sees its parameters.
pub const RECORDING_HINT: &str = "recording_hint";

/// Why `result` of `method` (called with `p`) missed its goal; `None` when it met it, or the
/// method has no goal to miss.
pub(crate) fn of(method: &str, p: &Value, result: &Value) -> Option<String> {
    let rule = RULES.iter().find(|(m, _)| *m == method)?.1;
    rule(p, result)
}

type Rule = fn(&Value, &Value) -> Option<String>;

/// Each method that can return a soft negative, and how it says so. Methods that return a list
/// (`apps`, `logs`, `network_flows`) aren't here: nothing found is an answer.
const RULES: &[(&str, Rule)] = &[
    ("wait_idle", wait_idle),
    ("wait_for_app_state", wait_for_app_state),
    ("wait_for", wait_for),
    ("media_session", media_session),
    ("set_ui_state", set_ui_state),
    ("navigate_to", navigate_to),
    ("audio_wait", audio_wait),
    ("prototype", prototype_event),
    ("plan_run", plan_run),
    ("screenshot_compare", compare),
    ("screen_compare", compare),
    ("host_app", host_app),
    ("prototype_run", host_app),
    ("host_test", host_test),
    ("android_test", host_test),
    ("build_app", build_app),
    ("apk_check", apk_check),
];

/// `apk_check` found something that stops the app. What only may fail is an answer.
fn apk_check(_: &Value, r: &Value) -> Option<String> {
    let stops = r["findings"].as_array()?.iter().find(|f| f["severity"] == json!("will_fail"))?;
    Some(format!("{}: {} ({})", text(&stops["file"]), text(&stops["message"]), text(&stops["code"])))
}

/// `build_app`'s build left no app: its first error, or that it ran out of time.
fn build_app(_: &Value, r: &Value) -> Option<String> {
    let first = r["errors"][0].as_str().unwrap_or("it printed nothing").trim();
    match r["status"].as_str()? {
        "built" => None,
        "no_artifact" => Some(first.to_owned()),
        "timeout" => Some(format!("the build was stopped at its deadline after {} ms (give a longer timeout_s)", r["duration_ms"])),
        _ => Some(format!("the build failed: {first}")),
    }
}

/// `host_app`'s or `prototype_run`'s run didn't do all its steps: which one, or how it ended.
fn host_app(_: &Value, r: &Value) -> Option<String> {
    (r["ok"] == json!(false)).then(|| r["error"].as_str().unwrap_or("the run didn't finish").to_owned())
}

/// `host_test`'s run didn't pass: the tests that failed, or how the process ended.
fn host_test(_: &Value, r: &Value) -> Option<String> {
    if r["passed"] != json!(false) {
        return None;
    }
    let count = |k: &str| r[k].as_u64().unwrap_or(0);
    Some(match r["status"].as_str().unwrap_or("failed") {
        "failed" => format!("{} test(s) failed and {} errored of {} run", count("failures"), count("errors"), count("tests")),
        "no_tests" => "no test ran: nothing in the files matched, or the filter matched none".to_owned(),
        how => {
            let during = r["ending"]["during"]["test"].as_str().map(|t| format!(" in `{t}`")).unwrap_or_default();
            format!("the test run ended with {how}{during} instead of finishing")
        }
    })
}

/// The screen went still, but the input it waited to see drawn never produced a frame.
fn wait_idle(_: &Value, r: &Value) -> Option<String> {
    (r.get("first_frame_ms").is_some_and(Value::is_null))
        .then(|| "the screen went still, but the input's first frame never came within the cap".to_owned())
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("?")
}

fn wait_for_app_state(p: &Value, r: &Value) -> Option<String> {
    (r["matched"] == json!(false)).then(|| {
        format!("{} wasn't {} within {} ms (it is {})", text(&p["bundle_id"]), text(&p["state"]), r["waited_ms"], text(&r["state"]))
    })
}

fn media_session(p: &Value, r: &Value) -> Option<String> {
    (r["matched"] == json!(false)).then(|| format!("no media session was {} within {} ms", text(&p["state"]), r["waited_ms"]))
}

fn wait_for(_: &Value, r: &Value) -> Option<String> {
    (r["matched"] == json!(false)).then(|| format!("{} didn't come within {} ms: {}", text(&r["for"]), r["waited_ms"], text(&r["reason"])))
}

fn navigate_to(_: &Value, r: &Value) -> Option<String> {
    (r["reached"] == json!(false)).then(|| format!("`{}` wasn't reached: {}", text(&r["screen"]), text(&r["error"])))
}

fn set_ui_state(_: &Value, r: &Value) -> Option<String> {
    let bad = r["fields"].as_array().into_iter().flatten().find(|f| f["ok"] == json!(false) && f["not_attempted"] != json!(true));
    let bad = bad.or_else(|| r["fields"].as_array().into_iter().flatten().find(|f| f["ok"] == json!(false)));
    (r["set"] == json!(false)).then(|| {
        let none = Value::Null;
        let f = bad.unwrap_or(&none);
        format!("the form isn't as asked: {}: {}", f["selector"], text(&f["error"]))
    })
}

fn audio_wait(_: &Value, r: &Value) -> Option<String> {
    (r["matched"] == json!(false))
        .then(|| format!("the audio wasn't {} within {} ms", r["until"].as_str().unwrap_or("as asked"), r["waited_ms"]))
}

/// `prototype`'s `await_event` that heard nothing in time.
fn prototype_event(_: &Value, r: &Value) -> Option<String> {
    (r["timed_out"] == json!(true)).then(|| format!("no event came within {} ms", r["waited_ms"]))
}

/// Every end but `passed` (and `skipped`: a plan whose `requires:` the device doesn't meet is no failure).
fn plan_run(_: &Value, r: &Value) -> Option<String> {
    let status = r["status"].as_str()?;
    if matches!(status, "passed" | "skipped") {
        return None;
    }
    Some(match r["error"].as_str() {
        Some(e) => format!("the plan {status}: {e}"),
        None => format!("the plan {status}"),
    })
}

fn compare(_: &Value, r: &Value) -> Option<String> {
    (r["same"] == json!(false)).then(|| match r["changed_pct"].as_f64() {
        Some(pct) => format!("the images differ ({pct}% changed)"),
        None => format!("the screens differ: {}", r["reasons"]),
    })
}

/// `result` with `failure` when the method reports a missed goal. An answer that already has one
/// (a method's own) is kept.
pub(crate) fn mark(method: &str, p: &Value, mut result: Value) -> Value {
    if let Some(reason) = of(method, p, &result)
        && let Some(o) = result.as_object_mut()
    {
        o.entry("failure").or_insert(Value::String(reason));
    }
    result
}

/// Whether `p` asks for the recording note. Anything but a boolean is refused.
pub(crate) fn hint_wanted(p: &Value) -> Result<bool, String> {
    match p.get(RECORDING_HINT) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(v) => Err(format!("`{RECORDING_HINT}` is true or false, not {v}")),
    }
}

/// `p` without the hint, so a method that rejects unknown parameters never sees it.
pub(crate) fn without_hint(p: &Value) -> std::borrow::Cow<'_, Value> {
    if p.get(RECORDING_HINT).is_none() {
        return std::borrow::Cow::Borrowed(p);
    }
    let mut rest = p.clone();
    if let Some(o) = rest.as_object_mut() {
        o.remove(RECORDING_HINT);
    }
    std::borrow::Cow::Owned(rest)
}

/// `result` with `recording` from a `record_status` answer (`takes: [{id, state, t_ns}]`): the
/// oldest take still recording, and how long it has run. Nothing is added when none is.
pub(crate) fn note_recording(mut result: Value, status: &Value) -> Value {
    let take = status["takes"].as_array().into_iter().flatten().find(|t| t["state"] == json!("recording"));
    if let (Some(take), Some(o)) = (take, result.as_object_mut()) {
        let elapsed_ms = take["t_ns"].as_u64().unwrap_or(0) / 1_000_000;
        o.entry("recording").or_insert(json!({"id": take["id"], "elapsed_ms": elapsed_ms}));
    }
    result
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn failure(method: &str, p: Value, r: Value) -> Option<String> {
        mark(method, &p, r)["failure"].as_str().map(str::to_owned)
    }

    #[test]
    fn wait_idle_fails_only_when_the_inputs_first_frame_never_came() {
        assert!(failure("wait_idle", json!({}), json!({"waited_ms": 300, "frames": 0, "first_frame_ms": null})).is_some());
        assert_eq!(failure("wait_idle", json!({}), json!({"waited_ms": 300, "frames": 2, "first_frame_ms": 40})), None);
        assert_eq!(failure("wait_idle", json!({}), json!({"waited_ms": 300, "frames": 2})), None);
    }

    #[test]
    fn a_wait_that_didnt_match_fails_and_one_that_did_doesnt() {
        let p = json!({"bundle_id": "com.example", "state": "foreground"});
        let missed = failure("wait_for_app_state", p.clone(), json!({"state": "background", "matched": false, "waited_ms": 350}));
        assert_eq!(missed.as_deref(), Some("com.example wasn't foreground within 350 ms (it is background)"));
        assert_eq!(failure("wait_for_app_state", p, json!({"state": "foreground", "matched": true, "waited_ms": 90})), None);
        let missed =
            failure("wait_for", json!({}), json!({"for": "appear", "matched": false, "waited_ms": 400, "reason": "no element matches"}));
        assert_eq!(missed.as_deref(), Some("appear didn't come within 400 ms: no element matches"));
        assert_eq!(failure("wait_for", json!({}), json!({"for": "appear", "matched": true, "waited_ms": 4})), None);
        assert!(failure("audio_wait", json!({}), json!({"matched": false, "until": "tone", "waited_ms": 500})).is_some());
        assert_eq!(failure("audio_wait", json!({}), json!({"matched": true, "until": "tone", "waited_ms": 5})), None);
        assert!(failure("prototype", json!({}), json!({"id": "a", "event": null, "timed_out": true, "waited_ms": 9})).is_some());
        assert_eq!(failure("prototype", json!({}), json!({"id": "a", "event": {}, "timed_out": false, "waited_ms": 9})), None);
    }

    #[test]
    fn a_plan_that_didnt_pass_fails_but_a_skipped_one_doesnt() {
        let failed = failure("plan_run", json!({}), json!({"status": "failed", "error": "step 2: no such element"}));
        assert_eq!(failed.as_deref(), Some("the plan failed: step 2: no such element"));
        assert!(failure("plan_run", json!({}), json!({"status": "canceled"})).is_some());
        assert_eq!(failure("plan_run", json!({}), json!({"status": "passed"})), None);
        assert_eq!(failure("plan_run", json!({}), json!({"status": "skipped", "error": "requires ios"})), None);
    }

    #[test]
    fn a_compare_that_differs_fails() {
        assert!(failure("screenshot_compare", json!({}), json!({"same": false, "changed_pct": 4.2})).unwrap().contains("4.2%"));
        assert!(failure("screen_compare", json!({}), json!({"same": false, "reasons": ["a"]})).is_some());
        assert_eq!(failure("screenshot_compare", json!({}), json!({"same": true, "changed_pct": 0.0})), None);
    }

    #[test]
    fn other_methods_and_lists_are_never_marked() {
        assert_eq!(failure("logs", json!({}), json!({"matched": false, "lines": []})), None);
        assert_eq!(mark("devices", &json!({}), json!([])), json!([]));
    }

    #[test]
    fn a_method_s_own_failure_is_kept() {
        let r = mark("plan_run", &json!({}), json!({"status": "failed", "failure": "mine"}));
        assert_eq!(r["failure"], "mine");
    }

    #[test]
    fn the_recording_note_is_off_unless_asked_and_names_the_running_take() {
        assert_eq!(hint_wanted(&json!({})), Ok(false));
        assert_eq!(hint_wanted(&json!({"recording_hint": true})), Ok(true));
        assert!(hint_wanted(&json!({"recording_hint": "yes"})).is_err());
        assert!(without_hint(&json!({"recording_hint": true, "device": "x"})).get(RECORDING_HINT).is_none());
        let status = json!({"takes": [{"id": "r1", "state": "finalizing", "t_ns": 1}, {"id": "r2", "state": "recording", "t_ns": 5_000_000_000u64}]});
        assert_eq!(note_recording(json!({"ok": 1}), &status)["recording"], json!({"id": "r2", "elapsed_ms": 5000}));
        assert_eq!(note_recording(json!({"ok": 1}), &json!({"takes": []})), json!({"ok": 1}));
    }

    #[test]
    fn the_table_sets_it_on_a_real_call_and_a_bad_hint_is_refused() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/compare");
        let shot = |name: &str| dir.join(name).display().to_string();
        let mut s = crate::methods::Session::default();
        let call = |s: &mut crate::methods::Session, b: &str, extra: Value| {
            let mut p = json!({"a": shot("screen.png"), "b": shot(b)});
            p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            crate::methods::call(s, "screenshot_compare", &p)
        };
        let same = call(&mut s, "screen.png", json!({})).expect("same");
        assert!(same.get("failure").is_none(), "{same}");
        let differs = call(&mut s, "moved_button.png", json!({"recording_hint": true})).expect("differs");
        assert!(differs["failure"].as_str().unwrap().starts_with("the images differ"), "{differs}");
        assert!(differs["same"] == json!(false) && differs.get("recording").is_none(), "existing fields stay: {differs}");
        assert!(call(&mut s, "screen.png", json!({"recording_hint": "yes"})).is_err());
    }
}
