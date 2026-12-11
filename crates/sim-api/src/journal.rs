//! The mutation journal (#2462): `journal`, `journal_revert`, and the hook `methods::call` runs
//! around a setter. Under a `device_lease`, a journaled setter reads the value it replaces before it
//! runs and records it (`sim_core::journal`: the first prior wins); when the lease ends (`release`,
//! `force`, its connection closing, its ttl) or `journal_revert` runs, the priors go back, newest
//! first, each compared against the device before it is written.
//!
//! Which setters journal is [`COVERAGE`]: data, one row per method. The first slice is Android's
//! `settings` (`put` and `delete`, #2444), whose prior reader is its own `get` on the path the
//! setter runs on (`backend` is passed through, so a native setter reads natively and a stock one
//! over adb). A revert tries the path the setter ran on and falls back to `auto` when that path
//! has gone, and each row says which ran. The other setters are listed `Pending`: a test keeps
//! the table covering every setter the journal's design names, so none is forgotten.
//!
//! The journal lives in the server process, as leases do: nothing is kept across a restart.

use std::cell::Cell;
use std::sync::{Mutex, MutexGuard};

use serde_json::{Value, json};
use sim_core::journal::{Change, Decision, Entry, Journal, Prior, State};
use sim_core::platform::Platform;

use crate::methods::Session;
use crate::params::{opt_bool, opt_u64, str_param};

pub const METHODS: &[&str] = &["journal", "journal_revert"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// How a method that changes a device takes part in the journal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coverage {
    /// Records its prior (kind, and the reader that reads it).
    Journaled(&'static str, &'static str),
    /// Not journaled yet: its prior reader isn't built (the setters #2462 names).
    Pending,
}

/// Every setter the journal's design names and where it stands. A method that journals reads its
/// prior with the method named as its reader (a read half of its own).
pub const COVERAGE: &[(&str, Coverage)] = &[
    ("settings", Coverage::Journaled("setting:<namespace>:<key>", "settings get")),
    ("locale", Coverage::Pending),
    ("location", Coverage::Pending),
    ("status_bar", Coverage::Pending),
    ("network_shape", Coverage::Pending),
    ("privacy", Coverage::Pending),
    ("ime", Coverage::Pending),
    ("rotate", Coverage::Pending),
    ("system", Coverage::Pending),
    ("display_profile", Coverage::Pending),
    ("app_links", Coverage::Pending),
];

static JOURNAL: Mutex<Journal> = Mutex::new(Journal::new());

fn journal() -> MutexGuard<'static, Journal> {
    JOURNAL.lock().unwrap_or_else(|e| e.into_inner())
}

thread_local! {
    /// Set while a revert runs on this thread: the setters it calls record nothing.
    static REVERTING: Cell<bool> = const { Cell::new(false) };
}

/// Sets [`REVERTING`] while it lives, and clears it on drop, a panic included.
struct Reverting;

impl Reverting {
    fn enter() -> Reverting {
        REVERTING.with(|r| r.set(true));
        Reverting
    }
}

impl Drop for Reverting {
    fn drop(&mut self) {
        REVERTING.with(|r| r.set(false));
    }
}

/// Milliseconds on this process's monotonic clock: what the retry backoff is measured on.
fn now_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    u64::try_from(START.get_or_init(std::time::Instant::now).elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Whether any entry waits on a lease's end: the maintainer keeps looking while one does.
pub(crate) fn waits() -> bool {
    !journal().lapsed(|_| None).is_empty()
}

/// A setter's prior, read before it ran.
pub(crate) struct Pending {
    device: String,
    owner: String,
    method: &'static str,
    kind: String,
    key: String,
    prior: Prior,
    target: Value,
    delete: bool,
}

/// Before a setter: reads the value it will replace, when the device is leased. `None` for any
/// other call.
pub(crate) fn before(s: &mut Session, method: &str, p: &Value) -> Option<Pending> {
    if method != "settings" || REVERTING.with(Cell::get) || !matches!(str_param(p, "action"), Some("put" | "delete")) {
        return None;
    }
    let (Some(ns), Some(key)) = (str_param(p, "namespace"), str_param(p, "key")) else { return None };
    let device = crate::lease::device_key(s, p).ok()?;
    let owner = crate::lease::holder(&device)?;
    let (platform, id) = crate::methods::resolve(s, p).ok()?;
    if platform != Platform::Android {
        return None;
    }
    let mut target = json!({"device": id, "platform": "android", "namespace": ns, "key": key});
    if let Some(user) = p.get("user").filter(|u| !u.is_null()) {
        target["user"] = user.clone();
    }
    let mut read = target.clone();
    read["action"] = json!("get");
    if let Some(backend) = p.get("backend").filter(|b| !b.is_null()) {
        read["backend"] = backend.clone();
    }
    let prior = match crate::methods::call(s, "settings", &read) {
        Ok(got) => Prior::from_read(got["value"].as_str().map(str::to_owned)),
        Err(why) => Prior::Unobservable(why),
    };
    Some(Pending {
        device,
        owner,
        method: "settings",
        kind: format!("setting:{ns}:{key}"),
        key: key.to_owned(),
        prior,
        target,
        delete: str_param(p, "action") == Some("delete"),
    })
}

/// After a setter: records `pending` when the setter worked.
pub(crate) fn after(pending: Option<Pending>, result: &Result<Value, String>) {
    let (Some(pending), Ok(made)) = (pending, result) else { return };
    let applied = if pending.delete { None } else { made["value"].as_str().map(str::to_owned) };
    journal().record(Change {
        device: &pending.device,
        owner: &pending.owner,
        kind: &pending.kind,
        key: &pending.key,
        method: pending.method,
        backend_used: made["backend_used"].as_str(),
        prior: pending.prior,
        applied,
        target: pending.target,
    });
    crate::awake::maintain();
}

pub fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    let device = crate::lease::device_key(s, p)?;
    let holder = crate::lease::holder(&device);
    if method == "journal" {
        let reveal = opt_bool(p, "reveal")?.unwrap_or(false);
        let entries: Vec<Value> = journal().entries(&device).iter().map(|e| e.to_json(reveal)).collect();
        let dirty: Vec<&Value> =
            entries.iter().filter(|e| matches!(e["state"].as_str(), Some("revert_failed" | "diverged" | "abandoned"))).collect();
        let covered = |c: fn(&Coverage) -> bool| COVERAGE.iter().filter(|(_, how)| c(how)).map(|(m, _)| *m).collect::<Vec<_>>();
        return Ok(json!({"device": device, "holder": holder, "count": entries.len(), "dirty": !dirty.is_empty(), "entries": entries,
            "journaled": covered(|c| matches!(c, Coverage::Journaled(..))), "not_journaled": covered(|c| *c == Coverage::Pending)}));
    }
    let plan = journal().plan(&device, None, opt_u64(p, "to_seq"), None);
    let steps = revert(s, plan);
    let reverted = steps.iter().filter(|r| r["outcome"] == "reverted").count();
    Ok(json!({"device": device, "reverted": reverted, "steps": steps}))
}

/// Puts `plan`'s entries back, one row each. Calls are made as part of the call that asked.
fn revert(s: &mut Session, plan: Vec<Entry>) -> Vec<Value> {
    let _reverting = Reverting::enter();
    plan.iter().map(|e| revert_one(s, e)).collect()
}

fn revert_one(s: &mut Session, e: &Entry) -> Value {
    let step = |state: State, outcome: &str, used: Option<&str>, error: Option<String>| {
        // A failure waits and is retried a few times, then is abandoned (sim_core::journal::MAX_ATTEMPTS).
        let state = match state {
            State::RevertFailed => journal().failed(e.seq, now_ms()),
            done => {
                journal().mark(e.seq, done);
                done
            }
        };
        let mut row = json!({"seq": e.seq, "kind": e.kind, "key": e.key, "outcome": outcome, "state": state.name(), "backend_used": used});
        if let Some(error) = error {
            row["error"] = json!(error);
        }
        row
    };
    // The path the setter ran on first; `auto` if that one has gone.
    let tries: Vec<Option<&str>> = vec![e.backend_used.as_deref(), None];
    let mut last = String::new();
    for path in tries {
        let with = |action: &str, extra: Option<(&str, Value)>| {
            let mut q = e.target.clone();
            q["action"] = json!(action);
            if let Some(path) = path {
                q["backend"] = json!(path);
            }
            if let Some((k, v)) = extra {
                q[k] = v;
            }
            q
        };
        let got = match crate::lease::trusted(|| crate::methods::call(s, "settings", &with("get", None))) {
            Ok(got) => got,
            Err(why) => {
                last = why;
                continue;
            }
        };
        let used = got["backend_used"].as_str().map(str::to_owned);
        let used = used.as_deref();
        let current = got["value"].as_str();
        return match sim_core::journal::decide(e, current) {
            Decision::AlreadyBack => step(State::Reverted, "reverted", used, None),
            Decision::Diverged => step(State::Diverged, "diverged", used, None),
            Decision::Unrevertable(why) => step(State::Abandoned, "revert_failed", used, Some(format!("the prior is unknown: {why}"))),
            Decision::Write(back) => {
                let write = match back {
                    Some(v) => with("put", Some(("value", json!(v)))),
                    None => with("delete", None),
                };
                match crate::lease::trusted(|| crate::methods::call(s, "settings", &write)) {
                    Ok(done) => step(State::Reverted, "reverted", done["backend_used"].as_str().or(used), None),
                    Err(why) => step(State::RevertFailed, "revert_failed", used, Some(why)),
                }
            }
        };
    }
    step(State::RevertFailed, "revert_failed", None, Some(last))
}

/// Puts back what leases that ended changed, for the device keys `device` picks: one row per
/// device, in the shape of `awake`'s (`{device, restored: [kinds], unfollowed: false, error?}`).
pub(crate) fn settle_where(s: &mut Session, device: impl Fn(&str) -> bool) -> Vec<Value> {
    let lapsed = journal().lapsed(crate::lease::holder);
    let mut rows = Vec::new();
    for (key, owner) in lapsed.into_iter().filter(|(d, _)| device(d)) {
        let plan = journal().plan(&key, Some(&owner), None, Some(now_ms()));
        if plan.is_empty() {
            continue;
        }
        // A device that was deleted has nothing to put back and never will: drop what waits on it.
        let target = &plan[0].target;
        if crate::methods::resolve(s, &json!({"device": target["device"], "platform": target["platform"]})).is_err() {
            let dropped = journal().forget_device(&key, &owner);
            rows.push(
                json!({"device": key, "restored": [], "unfollowed": false, "dropped": dropped, "error": "the device no longer exists"}),
            );
            continue;
        }
        let steps = revert(s, plan);
        journal().forget_closed(&key, &owner);
        let ok = |r: &&Value| r["outcome"] == "reverted";
        let mut row =
            json!({"device": key, "restored": steps.iter().filter(ok).map(|r| r["kind"].clone()).collect::<Vec<_>>(), "unfollowed": false});
        let failed: Vec<String> = steps
            .iter()
            .filter(|r| !ok(r) && r["outcome"] == "revert_failed")
            .map(|r| format!("{}: {}", r["kind"].as_str().unwrap_or(""), r["error"].as_str().unwrap_or("")))
            .collect();
        if !failed.is_empty() {
            row["error"] = json!(failed.join("; "));
        }
        let diverged = steps.iter().filter(|r| r["outcome"] == "diverged").count();
        if diverged > 0 {
            row["diverged"] = json!(diverged);
        }
        rows.push(row);
    }
    rows
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::methods::call;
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
        let mut seen = std::collections::BTreeSet::new();
        for (method, how) in COVERAGE {
            assert!(seen.insert(*method), "{method} twice");
            if let Coverage::Journaled(_, reader) = how {
                let (reads, action) = reader.split_once(' ').unwrap_or((reader, ""));
                assert!(crate::methods::METHODS.iter().any(|(m, ..)| m == &reads), "{method}'s reader {reads} isn't a method ({action})");
            }
        }
        for (method, _) in COVERAGE {
            assert!(
                crate::methods::METHODS.iter().any(|(m, ..)| m == method),
                "{method} is not a method: a rename leaves the journal's table behind"
            );
        }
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

    /// An entry whose revert can't work (its namespace is refused by the device) is retried after a
    /// delay, not at once, then abandoned and reported by `journal`; it stops the maintainer.
    #[test]
    fn a_revert_that_keeps_failing_backs_off_then_is_abandoned() {
        let (mut s, root, _adb, _emulator, _agent) = session("abandon");
        lease(&mut s);
        put(&mut s, "simee_g", "1", json!({})).expect("put");
        // Break the entry's address so every revert fails on the device.
        let key =
            crate::lease::device_key(&mut s, &json!({"device": NAME.with(|n| n.borrow().clone()), "platform": "android"})).expect("key");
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
        settle_where(&mut s, |d| d == key);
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
        let rows = settle_where(&mut s, |d| d == key);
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
}
