//! `simee-api-engine`'s `system_alert_policy::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use crate::table::alerts;
    pub(super) use serde_json::Value;
    pub(super) use sim_api_engine::system_alert_policy::*;
    pub(super) use sim_core::alert_policy::{Mode, Policy};
    pub(super) use std::collections::HashMap;
    pub(super) use std::sync::{Mutex, MutexGuard};
}
use of_source::*;

use serde_json::json;

#[test]
fn a_device_has_no_policy_until_one_is_set_and_off_clears_it() {
    crate::table::register_table();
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
    crate::table::register_table();
    call("policy-test-a", &json!({"mode": "deny"})).expect("a");
    assert_eq!(get("policy-test-a").map(|p| p.mode), Some(Mode::Deny));
    assert!(get("policy-test-b").is_none());
    call("policy-test-a", &json!({"mode": "off"})).expect("clear");
}

#[test]
fn a_bad_mode_or_match_sets_nothing() {
    crate::table::register_table();
    let d = "policy-test-bad";
    assert!(call(d, &json!({"mode": "always"})).expect_err("an error").contains("off|report|allow|deny|allow_once"));
    assert!(call(d, &json!({"mode": 3})).is_err());
    assert!(call(d, &json!({"mode": "allow", "match": [{"text_contains": "x"}]})).is_err());
    assert!(call(d, &json!({"match": [{"button": "OK"}]})).expect_err("an error").contains("goes with a `mode`"));
    assert!(get(d).is_none());
}

#[test]
fn setting_a_mode_replaces_the_whole_policy_match_included() {
    crate::table::register_table();
    let d = "policy-test-replace";
    call(d, &json!({"mode": "allow", "match": [{"button": "OK"}]})).expect("set");
    let again = call(d, &json!({"mode": "deny"})).expect("set again");
    assert_eq!(again["match"], json!([]));
    call(d, &json!({"mode": "off"})).expect("clear");
}
