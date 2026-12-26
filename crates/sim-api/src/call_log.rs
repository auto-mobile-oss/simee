//! A server's log line per API call (#4242): `simee serve` and `simee mcp` log a failed call as a
//! warning and one that worked at `debug`, with `method`, `device`, `session` or `lease`, `code`
//! (the error code, #4279) and `elapsed_ms`. A process with no logger of its own (the CLI, the
//! desktop) logs none. Only those names and numbers are written: a parameter's value or an error's
//! text can hold what was typed.

use std::cell::Cell;
use std::time::Duration;

use serde_json::Value;
use sim_core::serve_log::{self, Level};

const TARGET: &str = "sim_api::call";

thread_local! {
    /// How many calls run on this thread, one inside the other.
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Whether a call that works is logged too.
pub(crate) fn every_call() -> bool {
    serve_log::on(Level::Debug, TARGET)
}

/// A call under way in a process that logs calls.
pub(crate) struct Call {
    /// Not one that a method makes for its own work: its caller's line covers it.
    outer: bool,
}

impl Call {
    pub(crate) fn enter() -> Option<Call> {
        serve_log::on(Level::Warn, TARGET).then(|| Call { outer: DEPTH.replace(DEPTH.get() + 1) == 0 })
    }

    pub(crate) fn finish(self, method: &str, p: &Value, took: Duration, result: &Result<Value, String>) {
        let level = if result.is_ok() { Level::Debug } else { Level::Warn };
        if self.outer && serve_log::on(level, TARGET) {
            let message = if result.is_ok() { "simee: call done" } else { "simee: call failed" };
            serve_log::emit(level, TARGET, message, &fields(method, p, took, result));
        }
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        DEPTH.set(DEPTH.get() - 1);
    }
}

fn fields(method: &str, p: &Value, took: Duration, result: &Result<Value, String>) -> Vec<(&'static str, Value)> {
    let text = |key: &str| p.get(key).and_then(Value::as_str).filter(|v| !v.is_empty());
    let mut f = vec![("method", Value::from(method))];
    if let Some(device) = text("device").or_else(|| crate::lease::takes_device(method).then_some("booted")) {
        f.push(("device", device.into()));
    }
    let owner = text("owner");
    let session = owner.and_then(|o| o.strip_prefix(crate::session_broker::OWNER));
    if let Some(session) = session.or_else(|| text("session").filter(|_| crate::session_broker::is_method(method))) {
        f.push(("session", session.into()));
    } else if let Some(owner) = owner {
        f.push(("lease", owner.into()));
    }
    if let Err(e) = result {
        f.push(("code", sim_core::error_detail::classify(e).code.into()));
    }
    f.push(("elapsed_ms", u64::try_from(took.as_millis()).unwrap_or(u64::MAX).into()));
    f
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn line(method: &str, p: Value, result: Result<Value, String>) -> Value {
        fields(method, &p, Duration::from_millis(12), &result)
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect::<serde_json::Map<_, _>>()
            .into()
    }

    #[test]
    fn a_failed_call_names_its_device_owner_and_code_and_nothing_it_was_given() {
        let failed =
            line("type", json!({"device": "q38", "text": "hunter2", "owner": "session:s1"}), Err("typing hunter2 timed out".into()));
        assert_eq!(failed, json!({"method": "type", "device": "q38", "session": "s1", "code": "timeout", "elapsed_ms": 12}));
        let leased = line("tap", json!({"x": 1, "y": 1, "owner": "ci"}), Err("no device matches `booted`".into()));
        assert_eq!(leased, json!({"method": "tap", "device": "booted", "lease": "ci", "code": "device_not_found", "elapsed_ms": 12}));
    }

    #[test]
    fn a_call_that_works_has_no_code_and_one_without_a_device_names_none() {
        assert_eq!(line("devices", json!({}), Ok(json!([]))), json!({"method": "devices", "elapsed_ms": 12}));
        let closed = line("session_close", json!({"session": "s2"}), Ok(json!({})));
        assert_eq!((closed["session"].as_str(), closed.get("code")), (Some("s2"), None));
    }

    #[test]
    fn a_process_with_no_logger_logs_no_calls() {
        assert!(Call::enter().is_none() && !every_call());
    }
}
