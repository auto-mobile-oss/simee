//! An opt-in trace of API calls (#2738): with `SIMEE_CALL_TRACE` naming a file, every call
//! appends one JSON line: the method, the device asked for, the call's time in ms and whether it
//! succeeded, plus `wait_idle`'s own `waited_ms`, `frames` and `first_frame_ms` (when it waited for an
//! input's first frame; null when none came), and `backend_used`, the path a two-backend method ran
//! (`native` or `stock`, #3466). So a harness that drives simee can be measured from outside it
//! (how much of each step is the idle wait, how many waits time out), and can check which simee
//! method, on which path, a tool such as AutoMobile called for a step.
//! No parameter, result or error text is written: only the names and numbers above.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

/// The environment variable that turns the trace on: the file to append to.
pub(crate) const ENV: &str = "SIMEE_CALL_TRACE";

/// The trace file, when the trace is on.
pub(crate) fn path() -> Option<PathBuf> {
    std::env::var_os(ENV).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// One call's line.
pub(crate) fn line(method: &str, p: &Value, took: Duration, result: &Result<Value, String>) -> Value {
    let device = p.get("device").and_then(Value::as_str).unwrap_or("booted");
    let ms = (took.as_secs_f64() * 10_000.0).round() / 10.0;
    let mut l = json!({"method": method, "device": device, "ms": ms, "ok": result.is_ok()});
    if method == "wait_idle"
        && let Ok(r) = result
    {
        for key in ["waited_ms", "frames", "first_frame_ms"] {
            if let Some(v) = r.get(key) {
                l[key] = v.clone();
            }
        }
    }
    // Only the two path names `backend::run` writes, so no result text can reach the trace.
    if let Ok(r) = result
        && let Some(used) = r.get("backend_used").and_then(Value::as_str).filter(|u| matches!(*u, "native" | "stock"))
    {
        l["backend_used"] = json!(used);
    }
    l
}

/// Appends `line` to `path`; a trace that can't be written is skipped, never the call's failure.
pub(crate) fn append(path: &Path, line: &Value) {
    let mut text = line.to_string();
    text.push('\n');
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(text.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn a_wait_idle_line_carries_its_wait_and_the_call_time_around_it() {
        let ok: Result<Value, String> = Ok(json!({"waited_ms": 337, "frames": 4, "png": "AAAA"}));
        let l = line("wait_idle", &json!({"device": "q38", "quiet_ms": 300}), Duration::from_micros(352_400), &ok);
        assert_eq!(l, json!({"method": "wait_idle", "device": "q38", "ms": 352.4, "ok": true, "waited_ms": 337, "frames": 4}));
        // After an input: its first frame, or null when none came within the cap.
        for first in [json!(120), Value::Null] {
            let ok: Result<Value, String> = Ok(json!({"waited_ms": 420, "frames": 2, "first_frame_ms": first}));
            let l = line("wait_idle", &json!({"device": "q38"}), Duration::from_millis(425), &ok);
            assert_eq!(l["first_frame_ms"], first, "{l}");
            assert!(l.get("first_frame_ms").is_some(), "{l}");
        }
    }

    #[test]
    fn a_failed_call_says_so_without_its_message_or_parameters() {
        let failed: Result<Value, String> = Err("the screen kept changing: secret text typed".into());
        let l = line("type", &json!({"text": "hunter2"}), Duration::from_millis(12), &failed);
        assert_eq!(l, json!({"method": "type", "device": "booted", "ms": 12.0, "ok": false}));
        // Another method's result fields stay out (only `wait_idle`'s wait is copied).
        let l = line("tap", &json!({"device": "d"}), Duration::from_millis(3), &Ok(json!({"waited_ms": 1})));
        assert_eq!(l, json!({"method": "tap", "device": "d", "ms": 3.0, "ok": true}));
    }

    #[test]
    fn a_two_backend_call_says_which_path_ran_and_nothing_else_of_its_result() {
        let ok: Result<Value, String> =
            Ok(json!({"backend_used": "stock", "fallback_reason": "native failed: no agent", "value": "secret"}));
        let l = line("settings", &json!({"device": "emulator-5554", "backend": "auto"}), Duration::from_millis(40), &ok);
        assert_eq!(l, json!({"method": "settings", "device": "emulator-5554", "ms": 40.0, "ok": true, "backend_used": "stock"}));
        // Anything but a path name stays out, and so does a failed call's.
        let odd: Result<Value, String> = Ok(json!({"backend_used": "typed text"}));
        assert!(line("key", &json!({}), Duration::from_millis(1), &odd).get("backend_used").is_none());
        let failed: Result<Value, String> = Err("native and stock both failed".into());
        assert!(line("key", &json!({}), Duration::from_millis(1), &failed).get("backend_used").is_none());
    }

    #[test]
    fn lines_append_one_per_call() {
        let dir = sim_core::scratch::Scratch::new("simee-call-trace");
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("trace.jsonl");
        append(&path, &json!({"method": "tap"}));
        append(&path, &json!({"method": "wait_idle"}));
        let text = std::fs::read_to_string(&path).expect("written");
        assert_eq!(text, "{\"method\":\"tap\"}\n{\"method\":\"wait_idle\"}\n");
    }
}
