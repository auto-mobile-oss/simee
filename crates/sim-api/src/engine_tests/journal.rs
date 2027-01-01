//! `simee-api-engine`'s `journal::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use crate::journal_facets;
    pub(super) use crate::params::{opt_bool, opt_u64, str_param};
    pub(super) use crate::session::Session;
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_api_engine::journal::*;
    pub(super) use sim_core::journal::{Change, Decision, Entry, Journal, Prior, State, Superseded};
    pub(super) use sim_core::platform::Platform;
    pub(super) use sim_core::rotation::Rotation;
    pub(super) use std::cell::Cell;
    pub(super) use std::sync::{Mutex, MutexGuard};
}
use of_source::*;

use crate::table::call;
use sim_android::testing::{FakeAdb, FakeEmulator, FakeSettingsAgent, fake_adb, fake_emulator};

/// An Android session whose device has simee's settings agent running (the native path, with
/// state of its own), under the test's own scratch directory.
fn session(tag: &str) -> (Session, sim_core::scratch::Scratch, FakeAdb, FakeEmulator, FakeSettingsAgent) {
    let root = sim_core::scratch::Scratch::short(&format!("sa-jrnl-{tag}"));
    let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
    let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
    android.running_dir = Some(root.join("running"));
    // One device name per test: the lease table is the process's, and tests run side by side.
    let name = format!("phone-{tag}");
    android.create(&name, "system-images;android-36;google_apis;x86_64", None).expect("create");
    NAME.with(|n| *n.borrow_mut() = name.clone());
    let agent = FakeSettingsAgent::start();
    let adb = fake_adb(&android);
    let emulator = fake_emulator(&android, &name);
    adb.forward_to(agent.port);
    let dex = android.env.avd_home.with_file_name("simee-settings.dex");
    std::fs::write(&dex, b"dex").expect("dex");
    android.settings_agent_dex = Some(dex);
    (Session::with_android(android), root, adb, emulator, agent)
}

thread_local! {
    static NAME: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

fn run(s: &mut Session, method: &str, mut p: Value) -> Result<Value, String> {
    p["device"] = json!(NAME.with(|n| n.borrow().clone()));
    p["owner"] = json!("alice");
    p["platform"] = json!("android");
    call(s, method, &p)
}

fn put(s: &mut Session, key: &str, value: &str, extra: Value) -> Result<Value, String> {
    let mut p = json!({"action": "put", "namespace": "global", "key": key, "value": value, "owner": "alice"});
    for (k, v) in extra.as_object().into_iter().flatten() {
        p[k] = v.clone();
    }
    run(s, "settings", p)
}

fn get(s: &mut Session, key: &str) -> Value {
    run(s, "settings", json!({"action": "get", "namespace": "global", "key": key})).expect("get")["value"].clone()
}

/// Takes the lease the test's device is changed under, and keeps the maintainer from settling it.
fn lease(s: &mut Session) {
    run(s, "device_lease", json!({"action": "acquire", "owner": "alice", "ttl_s": 600})).expect("acquire");
    let key = crate::lease::device_key(s, &json!({"device": NAME.with(|n| n.borrow().clone()), "platform": "android"})).expect("key");
    crate::awake::own_key_for_test(&key);
}

#[test]
fn coverage_names_each_setter_once_and_every_journaled_one_has_a_reader() {
    crate::table::register_table();
    let mut seen = std::collections::BTreeSet::new();
    for (method, how) in COVERAGE {
        assert!(seen.insert(*method), "{method} twice");
        if let Coverage::Journaled(_, reader) = how {
            let (reads, action) = reader.split_once(' ').unwrap_or((reader, ""));
            assert!(crate::table::methods().iter().any(|(m, ..)| m == &reads), "{method}'s reader {reads} isn't a method ({action})");
        }
    }
    for (method, _) in COVERAGE {
        assert!(
            crate::table::methods().iter().any(|(m, ..)| m == method),
            "{method} is not a method: a rename leaves the journal's table behind"
        );
    }
}

const LATIN: &str = "com.google.android.inputmethod.latin/com.android.inputmethod.latin.LatinIME";
const CUSTOM: &str = "com.example.ime/.Service";

fn ime(s: &mut Session, action: &str, id: Option<&str>) -> Result<Value, String> {
    run(s, "ime", json!({"action": action, "id": id}))
}

fn secure(s: &mut Session, key: &str, value: &str) {
    run(s, "settings", json!({"action": "put", "namespace": "secure", "key": key, "value": value})).expect("seed");
}

#[test]
fn a_call_that_answers_already_is_not_recorded_as_a_change() {
    let (mut s, root, _adb, _emulator, _agent) = session("already");
    lease(&mut s);
    let p = json!({"device": NAME.with(|n| n.borrow().clone()), "platform": "android", "owner": "alice",
        "action": "put", "namespace": "global", "key": "k", "value": "1"});
    let entries = |s: &mut Session| run(s, "journal", json!({})).expect("journal")["count"].clone();
    let pending = before(&mut s, "settings", &p).expect("a leased setter's prior");
    after(&mut s, Some(pending), &Ok(sim_core::already::answer()));
    assert_eq!(entries(&mut s), json!(0), "nothing was changed");
    let pending = before(&mut s, "settings", &p).expect("prior");
    after(&mut s, Some(pending), &Ok(json!({"value": "1"})));
    assert_eq!(entries(&mut s), json!(1), "a real change is");
    let _ = std::fs::remove_dir_all(root);
}

/// A setter read whole before and after: the first prior wins over two changes, a change that
/// came to nothing isn't recorded, and the revert puts the conditions and airplane mode back.
#[test]
fn network_conditions_go_back_to_what_the_lease_found() {
    let (mut s, root, _adb, _emulator, _agent) = session("network");
    let profile = |s: &mut Session| run(s, "network_state", json!({})).expect("state")["profile"].clone();
    run(&mut s, "network_shape", json!({"latency_ms": 40})).expect("before the lease");
    let found = profile(&mut s);
    lease(&mut s);
    run(&mut s, "network_shape", json!({"latency_ms": 40})).expect("the same");
    assert_eq!(run(&mut s, "journal", json!({})).expect("journal")["count"], 0, "nothing moved");
    run(&mut s, "network_shape", json!({"preset": "3g", "offline": true})).expect("shape");
    run(&mut s, "network_clear", json!({})).expect("clear");
    let shown = run(&mut s, "journal", json!({"reveal": true})).expect("journal");
    assert_eq!((&shown["count"], &shown["entries"][0]["kind"]), (&json!(1), &json!("network")), "{shown}");
    assert_ne!(profile(&mut s), found);
    let out = run(&mut s, "journal_revert", json!({})).expect("revert");
    assert_eq!(out["reverted"], 1, "{out}");
    assert_eq!(profile(&mut s), found);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_setter_whose_prior_nothing_tells_says_why_it_is_not_journaled() {
    let (mut s, root, _adb, _emulator, _agent) = session("whynot");
    let listed = run(&mut s, "journal", json!({})).expect("journal");
    assert_eq!(listed["not_journaled"], json!(["location"]), "{listed}");
    assert!(listed["why_not"]["location"].as_str().is_some_and(|w| w.contains("which location")), "{listed}");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn coverage_lists_ime_and_rotate_as_journaled() {
    let how = |m: &str| COVERAGE.iter().find(|(name, _)| *name == m).map(|(_, c)| *c);
    for method in ["ime", "rotate"] {
        assert!(matches!(how(method), Some(Coverage::Journaled(..))), "{method}: {:?}", how(method));
    }
    let (mut s, root, _adb, _emulator, _agent) = session("coverage");
    let listed = run(&mut s, "journal", json!({})).expect("journal");
    let names = |k: &str| listed[k].as_array().expect(k).iter().filter_map(Value::as_str).collect::<Vec<_>>();
    assert!(["ime", "rotate"].iter().all(|m| names("journaled").contains(m) && !names("not_journaled").contains(m)), "{listed}");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn an_ime_change_is_reverted_to_the_prior_enabled_set_and_default() {
    let (mut s, root, _adb, _emulator, _agent) = session("ime");
    secure(&mut s, "default_input_method", LATIN);
    lease(&mut s);
    ime(&mut s, "enable", Some(CUSTOM)).expect("enable");
    ime(&mut s, "set", Some(CUSTOM)).expect("set");
    let now = ime(&mut s, "current", None).expect("current");
    assert_eq!((&now["current"], now["enabled"].as_array().map(Vec::len)), (&json!(CUSTOM), Some(2)), "{now}");
    let shown = run(&mut s, "journal", json!({"reveal": true})).expect("journal");
    let entry = |kind: &str| shown["entries"].as_array().expect("entries").iter().find(|e| e["kind"] == kind).cloned().expect(kind);
    assert_eq!(shown["count"], 2, "{shown}");
    assert_eq!(entry("ime:current")["prior"], json!({"value": LATIN}), "{shown}");
    assert_eq!(entry("ime:enabled")["prior"], json!({"value": LATIN}), "{shown}");
    let out = run(&mut s, "journal_revert", json!({})).expect("revert");
    assert_eq!(out["reverted"], 2, "{out}");
    let back = ime(&mut s, "current", None).expect("current");
    assert_eq!((&back["current"], &back["enabled"]), (&json!(LATIN), &json!([LATIN])), "{back}");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_lease_that_disables_its_own_default_keyboard_reverts_to_the_prior_one_exactly() {
    let (mut s, root, _adb, _emulator, _agent) = session("imeown");
    secure(&mut s, "default_input_method", LATIN);
    lease(&mut s);
    ime(&mut s, "enable", Some(CUSTOM)).expect("enable");
    ime(&mut s, "set", Some(CUSTOM)).expect("set");
    let out = run(&mut s, "journal_revert", json!({})).expect("revert");
    let rows: Vec<(&Value, &Value)> = out["steps"].as_array().expect("steps").iter().map(|r| (&r["kind"], &r["outcome"])).collect();
    assert_eq!(rows, [(&json!(ENABLED), &json!("reverted")), (&json!(CURRENT), &json!("reverted"))], "{out}");
    let back = ime(&mut s, "current", None).expect("current");
    assert_eq!((&back["current"], &back["enabled"]), (&json!(LATIN), &json!([LATIN])), "{back}");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn an_ime_that_was_disabled_is_enabled_again_by_the_revert() {
    let (mut s, root, _adb, _emulator, _agent) = session("imeoff");
    lease(&mut s);
    ime(&mut s, "disable", Some(LATIN)).expect("disable");
    assert_eq!(ime(&mut s, "current", None).expect("current")["enabled"], json!([]));
    let released = run(&mut s, "device_lease", json!({"action": "release", "owner": "alice"})).expect("release");
    assert!(released["restored"].to_string().contains("ime:enabled"), "{released}");
    assert_eq!(ime(&mut s, "current", None).expect("current")["enabled"], json!([LATIN]));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn an_ime_call_that_fails_records_nothing() {
    let (mut s, root, _adb, _emulator, _agent) = session("imefail");
    lease(&mut s);
    let refused = ime(&mut s, "enable", Some("com.example.nope/.Gone"));
    assert!(refused.is_err(), "{refused:?}");
    let listed = run(&mut s, "journal", json!({})).expect("journal");
    assert_eq!(listed["count"], 0, "{listed}");
    // Reads and an unleased device journal nothing either.
    ime(&mut s, "list", None).expect("list");
    assert_eq!(run(&mut s, "journal", json!({})).expect("journal")["count"], 0);
    let _ = std::fs::remove_dir_all(root);
}

/// `rotate`'s own call reads its settings back over adb, which the fake adb can't store, so
/// these run the hook around it: the prior is read, the device turns, the call's answer is recorded.
fn rotate_hook(s: &mut Session, p: Value) -> Option<Pending> {
    let mut p = p;
    p["device"] = json!(NAME.with(|n| n.borrow().clone()));
    p["platform"] = json!("android");
    before(s, "rotate", &p)
}

fn system(s: &mut Session, key: &str, value: &str) {
    run(s, "settings", json!({"action": "put", "namespace": "system", "key": key, "value": value})).expect("put");
}

#[test]
fn a_rotation_lock_and_turn_are_reverted_to_the_prior_pair() {
    let (mut s, root, _adb, _emulator, _agent) = session("rotate");
    system(&mut s, "accelerometer_rotation", "1");
    system(&mut s, "user_rotation", "0");
    lease(&mut s);
    let pending = rotate_hook(&mut s, json!({"lock": true, "user_rotation": 1}));
    {
        let _device = Reverting::enter();
        system(&mut s, "accelerometer_rotation", "0");
        system(&mut s, "user_rotation", "1");
    }
    after(&mut s, pending, &Ok(json!({"locked": true, "user_rotation": 1})));
    let shown = run(&mut s, "journal", json!({"reveal": true})).expect("journal");
    let rows: Vec<(&Value, &Value, &Value)> =
        shown["entries"].as_array().expect("entries").iter().map(|e| (&e["kind"], &e["prior"], &e["applied"])).collect();
    assert_eq!(
        rows,
        [
            (&json!("setting:system:user_rotation"), &json!({"value": "0"}), &json!({"value": "1"})),
            (&json!("setting:system:accelerometer_rotation"), &json!({"value": "1"}), &json!({"value": "0"})),
        ],
        "{shown}"
    );
    let out = run(&mut s, "journal_revert", json!({})).expect("revert");
    assert_eq!(out["reverted"], 2, "{out}");
    let read = |s: &mut Session, k: &str| {
        run(s, "settings", json!({"action": "get", "namespace": "system", "key": k})).expect("get")["value"].clone()
    };
    assert_eq!((read(&mut s, "accelerometer_rotation"), read(&mut s, "user_rotation")), (json!("1"), json!("0")));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn plain_turns_are_put_back_to_the_side_the_device_was_held_on() {
    let (mut s, root, _adb, _emulator, _agent) = session("turn");
    let held = |s: &mut Session| run(s, "sensor", json!({"name": "acceleration"})).expect("sensor")["values"].clone();
    run(&mut s, "rotate", json!({})).expect("before the lease");
    let before = held(&mut s);
    lease(&mut s);
    run(&mut s, "rotate", json!({})).expect("rotate");
    run(&mut s, "rotate", json!({})).expect("rotate");
    assert_ne!(held(&mut s), before);
    let shown = run(&mut s, "journal", json!({"reveal": true})).expect("journal");
    let rows: Vec<_> = shown["entries"].as_array().expect("entries").iter().map(|e| (&e["kind"], &e["prior"], &e["applied"])).collect();
    assert_eq!(rows, [(&json!("turn"), &json!({"value": "90"}), &json!({"value": "270"}))], "{shown}");
    let out = run(&mut s, "journal_revert", json!({})).expect("revert");
    assert_eq!((out["reverted"].clone(), held(&mut s)), (json!(1), before), "{out}");
    // A turn someone else made since is theirs.
    run(&mut s, "rotate", json!({})).expect("rotate");
    {
        let _other = Reverting::enter();
        run(&mut s, "rotate", json!({})).expect("someone else's");
    }
    let out = run(&mut s, "journal_revert", json!({})).expect("revert");
    assert_eq!(out["steps"][0]["outcome"], "diverged", "{out}");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_rotate_that_fails_or_changes_no_lock_records_nothing() {
    let (mut s, root, _adb, _emulator, _agent) = session("rotnone");
    lease(&mut s);
    let pending = rotate_hook(&mut s, json!({"lock": true}));
    assert!(pending.is_some(), "a lock change is read");
    after(&mut s, pending, &Err("the rotation lock reads None after setting it true".into()));
    assert_eq!(run(&mut s, "journal", json!({})).expect("journal")["count"], 0);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_put_under_a_lease_is_reverted_by_journal_revert_newest_first() {
    let (mut s, root, _adb, _emulator, agent) = session("revert");
    lease(&mut s);
    put(&mut s, "simee_a", "1", json!({})).expect("a");
    put(&mut s, "simee_a", "2", json!({})).expect("a again: the first prior stays");
    put(&mut s, "simee_b", "x", json!({})).expect("b");
    let listed = run(&mut s, "journal", json!({})).expect("journal");
    assert_eq!(listed["count"], 2, "{listed}");
    assert_eq!(listed["entries"][0]["backend_used"], "native");
    assert!(!listed.to_string().contains(r#""1""#) && listed["entries"][0]["prior"]["redacted"] == true, "redacted: {listed}");
    let shown = run(&mut s, "journal", json!({"reveal": true})).expect("reveal");
    assert_eq!(shown["entries"][0]["applied"], json!({"value": "2"}), "{shown}");
    let out = run(&mut s, "journal_revert", json!({})).expect("revert");
    let steps: Vec<(&Value, &Value)> = out["steps"].as_array().expect("steps").iter().map(|r| (&r["key"], &r["outcome"])).collect();
    assert_eq!(steps, [(&json!("simee_b"), &json!("reverted")), (&json!("simee_a"), &json!("reverted"))], "{out}");
    assert_eq!(out["steps"][0]["backend_used"], "native");
    assert_eq!((get(&mut s, "simee_a"), get(&mut s, "simee_b")), (Value::Null, Value::Null), "both put back to absent");
    let again = run(&mut s, "journal_revert", json!({})).expect("again");
    assert_eq!(again["steps"], json!([]), "nothing left to do");
    drop(agent);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_value_someone_else_changed_since_is_left_alone() {
    let (mut s, root, _adb, _emulator, agent) = session("diverged");
    lease(&mut s);
    put(&mut s, "simee_c", "mine", json!({})).expect("put");
    // Another tool changes it behind the lease: the agent's own table, as the guest's would be.
    for (row, value) in agent.rows.lock().expect("rows").iter_mut() {
        if row.2 == "simee_c" {
            *value = "theirs".into();
        }
    }
    let out = run(&mut s, "journal_revert", json!({})).expect("revert");
    assert_eq!(out["steps"][0]["outcome"], "diverged", "{out}");
    assert_eq!(out["reverted"], 0);
    assert_eq!(get(&mut s, "simee_c"), json!("theirs"), "left alone");
    let listed = run(&mut s, "journal", json!({})).expect("journal");
    assert_eq!((&listed["dirty"], &listed["entries"][0]["state"]), (&json!(true), &json!("diverged")), "{listed}");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn releasing_the_lease_reverts_what_it_changed_and_says_so() {
    let (mut s, root, _adb, _emulator, _agent) = session("release");
    lease(&mut s);
    put(&mut s, "simee_d", "7", json!({})).expect("put");
    assert_eq!(get(&mut s, "simee_d"), json!("7"));
    let released = run(&mut s, "device_lease", json!({"action": "release", "owner": "alice"})).expect("release");
    let rows: Vec<&Value> = released["restored"].as_array().expect("restored").iter().collect();
    assert!(rows.iter().any(|r| r["restored"] == json!(["setting:global:simee_d"])), "{released}");
    assert_eq!(get(&mut s, "simee_d"), Value::Null);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn nothing_is_journaled_without_a_lease_or_for_a_read() {
    let (mut s, root, _adb, _emulator, _agent) = session("nolease");
    let made = run(&mut s, "settings", json!({"action": "put", "namespace": "global", "key": "simee_e", "value": "1"}));
    assert!(made.is_ok(), "{made:?}");
    let listed = run(&mut s, "journal", json!({})).expect("journal");
    assert_eq!(listed["count"], 0, "{listed}");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_stock_setter_reads_its_prior_over_adb() {
    let (mut s, root, adb, _emulator, _agent) = session("stock");
    lease(&mut s);
    // The fake adb's `settings put` stores nothing, so the setter's own read-back refuses it and
    // nothing is journaled; what this pins is the prior being read on the setter's own path.
    let refused = put(&mut s, "simee_f", "1", json!({"backend": "stock"}));
    assert!(refused.is_err(), "{refused:?}");
    assert!(adb.calls().iter().any(|c| c.contains("settings") && c.contains("get") && c.contains("simee_f")), "{:?}", adb.calls());
    let listed = run(&mut s, "journal", json!({})).expect("journal");
    assert_eq!(listed["count"], 0, "a setter that failed leaves no entry: {listed}");
    let _ = std::fs::remove_dir_all(root);
}

/// A lapsed owner's entry is settled while the next holder's newer entry covers the same
/// setting: the device is left as the new holder has it, and his revert puts the lapsed owner's
/// prior back (#3746).
#[test]
fn a_lapsed_owners_change_is_undone_with_the_next_holders() {
    let (mut s, root, _adb, _emulator, _agent) = session("stacked");
    lease(&mut s);
    put(&mut s, "simee_s", "1", json!({})).expect("alice puts");
    let key = crate::lease::device_key(&mut s, &json!({"device": NAME.with(|n| n.borrow().clone()), "platform": "android"})).expect("key");
    let alice = journal().entries(&key).remove(0);
    {
        // The next holder's change: a write the journal didn't make, then his entry.
        let _device = Reverting::enter();
        put(&mut s, "simee_s", "2", json!({})).expect("bob writes");
    }
    journal().record(Change {
        device: &key,
        owner: "bob",
        kind: &alice.kind,
        key: &alice.key,
        method: "settings",
        backend_used: alice.backend_used.as_deref(),
        prior: Prior::Value("1".into()),
        applied: Some("2".into()),
        target: alice.target.clone(),
    });
    let row = revert_one(&mut s, &alice);
    assert_eq!((&row["outcome"], &row["state"]), (&json!("superseded"), &json!("reverted")), "{row}");
    assert_eq!(get(&mut s, "simee_s"), json!("2"), "settling alice's entry writes nothing");
    let out = run(&mut s, "journal_revert", json!({})).expect("revert");
    assert_eq!(out["reverted"], 1, "{out}");
    assert_eq!(get(&mut s, "simee_s"), Value::Null, "bob's revert puts back what alice found");
    let _ = std::fs::remove_dir_all(root);
}

/// An entry whose revert can't work (its namespace is refused by the device) is retried after a
/// delay, not at once, then abandoned and reported by `journal`; it stops the maintainer.
#[test]
fn a_revert_that_keeps_failing_backs_off_then_is_abandoned() {
    let (mut s, root, _adb, _emulator, _agent) = session("abandon");
    lease(&mut s);
    put(&mut s, "simee_g", "1", json!({})).expect("put");
    // Break the entry's address so every revert fails on the device.
    let key = crate::lease::device_key(&mut s, &json!({"device": NAME.with(|n| n.borrow().clone()), "platform": "android"})).expect("key");
    {
        let mut j = journal();
        let e = j.entries(&key).remove(0);
        j.forget_device(&key, "alice");
        let mut target = e.target.clone();
        target["namespace"] = json!("bogus");
        j.record(sim_core::journal::Change {
            device: &key,
            owner: "alice",
            kind: &e.kind,
            key: &e.key,
            method: "settings",
            backend_used: e.backend_used.as_deref(),
            prior: e.prior.clone(),
            applied: e.applied.clone(),
            target,
        });
    }
    run(&mut s, "device_lease", json!({"action": "release", "owner": "alice"})).expect("release");
    let after_release = run(&mut s, "journal", json!({})).expect("journal");
    assert_eq!(after_release["entries"][0]["state"], "revert_failed", "{after_release}");
    assert_eq!(after_release["entries"][0]["attempts"], 1, "{after_release}");
    // Inside its backoff a lease-end settle leaves it alone.
    settle_where(&mut s, |d| d == key, crate::lease::holder);
    let waiting = run(&mut s, "journal", json!({})).expect("journal");
    assert_eq!(waiting["entries"][0]["attempts"], 1, "backing off: {waiting}");
    for _ in 1..sim_core::journal::MAX_ATTEMPTS {
        run(&mut s, "journal_revert", json!({})).expect("revert on demand");
    }
    let done = run(&mut s, "journal", json!({})).expect("journal");
    assert_eq!((&done["entries"][0]["state"], &done["dirty"]), (&json!("abandoned"), &json!(true)), "{done}");
    assert!(!waits_for(&key), "nothing waits on it: the maintainer can stop");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_deleted_devices_entries_are_dropped_not_retried() {
    crate::table::register_table();
    let key = "journal-test-gone-device";
    crate::awake::own_key_for_test(key);
    journal().record(sim_core::journal::Change {
        device: key,
        owner: "alice",
        kind: "setting:global:k",
        key: "k",
        method: "settings",
        backend_used: None,
        prior: Prior::Absent,
        applied: Some("1".into()),
        target: json!({"device": "no-such-avd", "platform": "android", "namespace": "global", "key": "k"}),
    });
    let mut s = Session::default();
    let rows = settle_where(&mut s, |d| d == key, crate::lease::holder);
    assert_eq!(rows[0]["dropped"], 1, "{rows:?}");
    assert!(journal().entries(key).is_empty());
    assert!(!waits_for(key));
}

/// Whether an entry on `device` still waits on a lease's end.
fn waits_for(device: &str) -> bool {
    journal().lapsed(|_| None).iter().any(|(d, _)| d == device)
}

#[test]
fn the_revert_flag_clears_when_a_revert_panics() {
    let caught = std::panic::catch_unwind(|| {
        let _reverting = Reverting::enter();
        assert!(REVERTING.with(Cell::get));
        panic!("a revert died");
    });
    assert!(caught.is_err());
    assert!(!REVERTING.with(Cell::get), "the setters after it journal again");
}
