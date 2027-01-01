//! `logs {since_last_action}` (#4785): the log from the start of the last call that acted on the
//! device, AutoMobile's "logs since the last action". Every call that isn't a read is noted here as
//! it starts, by the name its caller gave the device: a tap pays for a map entry, not a lookup. The
//! names are resolved when the log is asked for. In this process's memory only, so a CLI call with
//! no `simee serve` behind it knows none.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use serde_json::{Value, json};

use crate::methods::Session;
use crate::params::str_param;

/// (device as named, `platform` as given) to when its last call began, in Unix ms.
static LAST: Mutex<BTreeMap<(String, String), i64>> = Mutex::new(BTreeMap::new());

fn key(p: &Value) -> (String, String) {
    (str_param(p, "device").unwrap_or("booted").to_owned(), str_param(p, "platform").unwrap_or_default().to_owned())
}

/// Notes a call about to run, when it acts on a device.
pub(crate) fn note(method: &str, p: &Value) {
    let reads = crate::catalog::call_effect(method, p).is_none_or(crate::catalog::Effect::read_only);
    // Emptying the log or a lease isn't something the device's apps react to.
    if reads || matches!(method, "logs" | "device_lease") || !crate::lease::takes_device(method) {
        return;
    }
    LAST.lock().unwrap_or_else(PoisonError::into_inner).insert(key(p), crate::ios_logs::wall_ms());
}

/// When the last noted call on the device `p` names began.
fn last(s: &mut Session, p: &Value) -> Result<Option<i64>, String> {
    let noted: Vec<_> = LAST.lock().unwrap_or_else(PoisonError::into_inner).clone().into_iter().collect();
    let wanted = crate::lease::device_key(s, p)?;
    let same = |s: &mut Session, name: &(String, String)| {
        let mut q = json!({"device": name.0});
        if !name.1.is_empty() {
            q["platform"] = json!(name.1);
        }
        *name == key(p) || crate::lease::device_key(s, &q).is_ok_and(|k| k == wanted)
    };
    Ok(noted.into_iter().filter(|(name, _)| same(s, name)).map(|(_, at)| at).max())
}

/// `p` as the `logs` call it stands for, and what to warn of: `since` at the last action, or, with
/// none known, at the start of the `last` window.
pub(crate) fn logs_params(s: &mut Session, p: &Value) -> Result<(Value, Option<&'static str>), String> {
    if ["since", "stream", "clear"].iter().any(|k| p.get(k).is_some_and(|v| !v.is_null() && *v != false)) {
        return Err("since_last_action is where the read starts: give it no since, stream or clear".into());
    }
    let window = sim_guest::input_check::last_window(str_param(p, "last").unwrap_or("1m"))?;
    let at = last(s, p)?;
    let mut q = p.clone();
    if let Some(o) = q.as_object_mut() {
        o.remove("since_last_action");
    }
    let start = || crate::ios_logs::wall_ms().saturating_sub(i64::try_from(window.as_millis()).unwrap_or(i64::MAX)).max(0);
    q["since"] = json!(at.unwrap_or_else(start));
    let none = "simee made no call that acted on this device in this process, so these are the lines of the `last` window";
    Ok((q, at.is_none().then_some(none)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_starts_at_the_last_call_that_acted_on_the_device() {
        crate::table::register_table();
        let mut s = Session::default();
        let udid = "4785AAAA-0000-4000-8000-000000004785";
        let ask = json!({"device": udid, "platform": "ios", "since_last_action": true, "last": "10s"});
        note("screenshot", &json!({"device": udid, "platform": "ios"}));
        let (q, warning) = logs_params(&mut s, &ask).expect("none yet");
        assert!(warning.is_some_and(|w| w.contains("no call that acted")));
        assert!(q["since"].as_i64().is_some_and(|at| (crate::ios_logs::wall_ms() - at - 10_000).abs() < 5_000), "the `last` window: {q}");

        let before = crate::ios_logs::wall_ms();
        // Named otherwise, the same device; a read and `logs` itself move nothing.
        note("tap", &json!({"device": udid.to_lowercase(), "platform": "ios"}));
        let after = crate::ios_logs::wall_ms();
        note("logs", &json!({"device": udid, "platform": "ios", "clear": true}));
        let (q, warning) = logs_params(&mut s, &ask).expect("tapped");
        assert_eq!(warning, None);
        assert!(q["since"].as_i64().is_some_and(|at| (before..=after).contains(&at)), "{q}");
        assert!(q.get("since_last_action").is_none() && q["last"] == "10s");
        let both = json!({"device": udid, "since": 5, "since_last_action": true});
        assert!(logs_params(&mut s, &both).expect_err("both").contains("give it no since"));
    }
}
