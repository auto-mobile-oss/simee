//! `system_alert_policy` (#4471): a device's opt-in answer to system alerts, applied by
//! `act_around.rs` before and after each `act`, `tap`, `swipe` and plan step. Off by default.
//!
//! The policy is `sim_core::alert_policy`'s: a mode (`report`, `allow`, `deny`, `allow_once`) and
//! optional `match` entries that name a button for an alert whose text contains something. It is
//! kept in the memory of the process that serves the API (as a `watch` feed is), per device, and
//! ends with that process: a CLI call that runs in-process (no `simee serve` to forward to) sets
//! nothing that outlasts it, so a front end that keeps no server passes `system_alerts` on the call. Android only: iOS answers
//! `unsupported` until its alerts land (#2449).

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use serde_json::{Value, json};
use sim_core::alert_policy::{Mode, Policy};

use crate::params::str_param;

static POLICIES: Mutex<Option<HashMap<String, Policy>>> = Mutex::new(None);

fn table() -> MutexGuard<'static, Option<HashMap<String, Policy>>> {
    POLICIES.lock().unwrap_or_else(|e| e.into_inner())
}

/// The policy set on device `udid`.
pub(crate) fn get(udid: &str) -> Option<Policy> {
    table().as_ref().and_then(|t| t.get(udid).cloned())
}

/// Whether any device has a policy: a cheap test for the dispatcher, which does nothing extra
/// around an input call while this is false.
pub(crate) fn any_set() -> bool {
    table().as_ref().is_some_and(|t| !t.is_empty())
}

fn set(udid: &str, policy: Option<Policy>) {
    let mut t = table();
    let t = t.get_or_insert_with(HashMap::new);
    match policy {
        Some(p) => {
            t.insert(udid.to_owned(), p);
        }
        None => {
            t.remove(udid);
        }
    }
}

fn describe(policy: Option<&Policy>) -> Value {
    match policy {
        None => json!({"mode": "off", "match": []}),
        Some(p) => json!({"mode": p.mode.as_str(), "match": p.matches}),
    }
}

/// Runs `system_alert_policy` on the Android device `udid`: without `mode` or `match`, reads the
/// policy; with `mode`, sets it (`off` clears it) together with `match`.
pub(crate) fn call(udid: &str, p: &Value) -> Result<Value, String> {
    let mode = match p.get("mode") {
        None | Some(Value::Null) => None,
        Some(_) => Some(Mode::parse(str_param(p, "mode").ok_or_else(|| format!("`mode` is one of {}", Mode::CHOICES))?)?),
    };
    let matches = Policy::matches_from(p.get("match"))?;
    match mode {
        None if !matches.is_empty() || p.get("match").is_some_and(|m| !m.is_null()) => {
            Err(format!("`match` goes with a `mode` (one of {}): the policy is set whole", Mode::CHOICES))
        }
        None => Ok(describe(get(udid).as_ref())),
        Some(None) => {
            set(udid, None);
            Ok(describe(None))
        }
        Some(Some(mode)) => {
            let policy = Policy { mode, matches };
            set(udid, Some(policy.clone()));
            Ok(describe(Some(&policy)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_has_no_policy_until_one_is_set_and_off_clears_it() {
        let d = "policy-test-set";
        assert_eq!(call(d, &json!({})).expect("read"), json!({"mode": "off", "match": []}));
        let set = call(d, &json!({"mode": "allow_once", "match": [{"text_contains": "camera", "button": "Don't allow"}]})).expect("set");
        assert_eq!(set["mode"], "allow_once");
        assert_eq!(set["match"][0]["button"], "Don't allow");
        assert_eq!(call(d, &json!({})).expect("read"), set);
        assert!(get(d).is_some() && any_set());
        assert_eq!(call(d, &json!({"mode": "off"})).expect("clear"), json!({"mode": "off", "match": []}));
        assert!(get(d).is_none());
    }

    #[test]
    fn policies_are_per_device() {
        call("policy-test-a", &json!({"mode": "deny"})).expect("a");
        assert_eq!(get("policy-test-a").map(|p| p.mode), Some(Mode::Deny));
        assert!(get("policy-test-b").is_none());
        call("policy-test-a", &json!({"mode": "off"})).expect("clear");
    }

    #[test]
    fn a_bad_mode_or_match_sets_nothing() {
        let d = "policy-test-bad";
        assert!(call(d, &json!({"mode": "always"})).expect_err("an error").contains("off|report|allow|deny|allow_once"));
        assert!(call(d, &json!({"mode": 3})).is_err());
        assert!(call(d, &json!({"mode": "allow", "match": [{"text_contains": "x"}]})).is_err());
        assert!(call(d, &json!({"match": [{"button": "OK"}]})).expect_err("an error").contains("goes with a `mode`"));
        assert!(get(d).is_none());
    }

    #[test]
    fn setting_a_mode_replaces_the_whole_policy_match_included() {
        let d = "policy-test-replace";
        call(d, &json!({"mode": "allow", "match": [{"button": "OK"}]})).expect("set");
        let again = call(d, &json!({"mode": "deny"})).expect("set again");
        assert_eq!(again["match"], json!([]));
        call(d, &json!({"mode": "off"})).expect("clear");
    }
}
