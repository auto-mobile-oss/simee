//! A session's `system_alert_policy` (#5512).

use super::super::alerts::{of_in, set_in};
use super::*;

fn with(policy: Value) -> Value {
    let mut p = want();
    p["system_alert_policy"] = policy;
    p
}

#[test]
fn a_policy_given_at_open_lasts_as_long_as_the_session_and_the_next_has_none() {
    let dir = state_dir("alerts");
    let mut t = Fake::new(&[("a", "Booted")]);
    let store = Store::new(&dir);
    assert_eq!(of_in(&store, "a"), None);
    let policy = json!({"mode": "deny", "match": [{"text_contains": "location", "button": "Only this time"}, {"leave": true}]});
    let opened = t.open(&dir, &with(policy.clone())).expect("opens");
    assert_eq!(opened["system_alert_policy"], policy);
    assert_eq!(of_in(&store, "a"), Some(Some(policy.clone())));
    // Another process reads the same one after a restart that reattaches the session.
    let mut after = Fake::new(&[("a", "Booted")]);
    let listed = list(&mut after, &dir, &json!({}), 1_500).expect("lists");
    assert_eq!(listed["sessions"][0]["system_alert_policy"], policy);
    assert_eq!(of_in(&Store::new(&dir), "A"), Some(Some(policy)));
    // A call replaces it.
    assert_eq!(set_in(&store, "a", Some(json!({"mode": "report", "match": []}))), Ok(true));
    assert_eq!(of_in(&store, "a").flatten().expect("a policy")["mode"], "report");

    close(&mut after, &dir, &json!({"session": opened["session"]}), 2_000).expect("closes");
    assert_eq!((of_in(&store, "a"), set_in(&store, "a", None)), (None, Ok(false)));
    let next = after.open(&dir, &want()).expect("opens");
    assert!(next.get("system_alert_policy").is_none());
    assert_eq!(of_in(&store, "a"), Some(None));
}

#[test]
fn a_session_that_lapses_or_loses_its_device_leaves_no_policy() {
    for lost in [false, true] {
        let dir = state_dir(if lost { "alerts-lost" } else { "alerts-lapsed" });
        let mut t = Fake::new(&[("a", "Booted")]);
        t.open(&dir, &with(json!({"mode": "allow"}))).expect("opens");
        if lost {
            t.devices.clear();
        }
        list(&mut t, &dir, &json!({}), if lost { 1_500 } else { 1_000 + IDLE_MS }).expect("recovers");
        assert_eq!(of_in(&Store::new(&dir), "a"), None, "lost: {lost}");
    }
}

#[test]
fn off_is_no_policy_and_a_bad_one_takes_no_device() {
    let dir = state_dir("alerts-bad");
    let mut t = Fake::new(&[("a", "Booted")]);
    for bad in
        [json!("deny"), json!({"mode": "always"}), json!({"match": [{"button": "OK"}]}), json!({"mode": "deny", "button": "OK"}), json!({})]
    {
        let err = t.open(&dir, &with(bad.clone())).expect_err("refused");
        assert!(err.starts_with("invalid_requirement: `system_alert_policy`"), "{bad}: {err}");
    }
    assert!(t.calls.is_empty());
    let opened = t.open(&dir, &with(json!({"mode": "off"}))).expect("opens");
    assert!(opened.get("system_alert_policy").is_none());
}
