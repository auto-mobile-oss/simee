//! How long a session lasts (#5119), on explicit clocks: nothing here waits for a window.

use sim_core::broker::liveness::SCAN_MS;

use super::super::live::Live;
use super::super::watch::{Found, Scans, since};
use super::*;

const T: u64 = 1_000;
const HOUR: u64 = 3_600_000;

/// A lease nobody needs to extend.
fn kept(_: &Lease) -> Result<(), String> {
    Ok(())
}

/// The session opened at `T`, on the table's own clock: [`open`] adds the real time it takes, and one
/// millisecond of that ends the idle window after the scan these tests expect to find it (#5251).
fn opened(t: &mut Fake, dir: &Path, extra: Value) -> String {
    let mut p = want();
    for (k, v) in extra.as_object().expect("an object") {
        p[k] = v.clone();
    }
    assert_eq!(t.clock.get(), T);
    t.open(dir, &p).expect("opens")["session"].as_str().expect("session").to_owned()
}

/// The session's row after a recovery at `now`.
fn row(t: &mut Fake, dir: &Path, session: &str, now: u64) -> Value {
    let all = list(t, dir, &json!({"all": true}), now).expect("lists");
    all["sessions"].as_array().expect("rows").iter().find(|r| r["session"] == session).expect("the session").clone()
}

fn state(t: &mut Fake, dir: &Path, session: &str, now: u64) -> (String, Value) {
    let row = row(t, dir, session, now);
    (row["state"].as_str().expect("state").to_owned(), row["close_reason"].clone())
}

fn is_open(t: &mut Fake, dir: &Path, session: &str, now: u64) -> bool {
    state(t, dir, session, now).0 == "open"
}

fn ended(why: &str) -> (String, Value) {
    ("closed".to_owned(), json!(why))
}

/// Scans every 2 s from `from` until one finds the session due, and answers when that was.
fn scan_until_due(dir: &Path, scans: &mut Scans, from: u64, limit: u64, mut before: impl FnMut(u64)) -> Option<u64> {
    let store = Store::new(dir);
    let mut now = from;
    while now <= limit {
        before(now);
        if scans.scan(&store, now, &kept).expect("scans").lapsed {
            return Some(now);
        }
        now += SCAN_MS;
    }
    None
}

#[test]
fn an_open_says_what_keeps_the_session_and_takes_no_ttl() {
    let dir = state_dir("rules");
    let mut t = Fake::new(&[("a", "Booted"), ("b", "Booted")]);
    let out = open(&mut t, &dir, &want(), T).expect("opens");
    assert_eq!(out["lease"], json!({"owner": out["owner"]}));
    assert_eq!(out["liveness"], json!({"one_shot": false, "idle_s": 120, "heartbeat_s": 2, "owner_gone_s": 8}));
    let mut p = want();
    (p["one_shot"], p["idle_s"]) = (json!(true), json!(3_600));
    let out = open(&mut t, &dir, &p, T).expect("opens");
    assert_eq!(out["liveness"], json!({"one_shot": true, "idle_s": 3_600}));

    let taken = t.leases.len();
    for (key, value, says) in [
        ("ttl_s", json!(600), "a session has no `ttl_s`"),
        ("idle_s", json!(600), "only a one-shot CLI session"),
        ("idle_s", json!("600"), "whole number of seconds"),
    ] {
        let mut p = want();
        p[key] = value;
        let err = open(&mut t, &dir, &p, T).expect_err("refused");
        assert!(err.starts_with("invalid_requirement:") && err.contains(says), "{key}: {err}");
    }
    let mut p = want();
    (p["one_shot"], p["idle_s"]) = (json!(true), json!(3_601));
    assert!(open(&mut t, &dir, &p, T).expect_err("over an hour").contains("idle_s must be 10-3600"));
    assert_eq!(t.leases.len(), taken, "nothing was taken");
}

/// The idle window runs from the ready device, however long the boot took, and the device lease
/// outlasts it.
#[test]
fn the_idle_window_starts_when_the_device_is_ready() {
    let dir = state_dir("idle-ready");
    let mut t = Fake::new(&[("Pixel", "Shutdown")]);
    t.boot_ms = 40_000;
    let out = t.open(&dir, &want()).expect("opens");
    let leases: Vec<_> = t.called("device_lease").iter().filter(|p| p["action"] != "status").map(|p| (&p["action"], &p["ttl_s"])).collect();
    assert_eq!(format!("{leases:?}"), r#"[(String("acquire"), Number(660)), (String("renew"), Number(240))]"#);
    let id = out["session"].as_str().expect("session");
    let ready = T + 40_000;
    assert!(is_open(&mut t, &dir, id, ready + IDLE_MS - 1));
    assert_eq!(state(&mut t, &dir, id, ready + IDLE_MS), ended("idle_timeout"));
    assert_eq!(t.called("reset").len(), 1);
    assert!(t.leases.is_empty());
}

#[test]
fn a_session_is_never_released_during_a_call_and_its_window_starts_at_the_calls_end() {
    let dir = state_dir("in-flight");
    let mut t = Fake::new(&[("a", "Booted")]);
    let id = opened(&mut t, &dir, json!({}));
    let clock = Cell::new(T + 60_000);
    let now = || clock.get();
    let live = Live::new(&dir);
    let plan = live.enter(&id, &now, &kept).expect("enters").expect("a session's call");
    let tap = live.enter(&id, &now, &kept).expect("enters").expect("a second call at once");
    since::set(1);
    // Ten hours of one call, with no heartbeat and nothing else.
    assert!(is_open(&mut t, &dir, &id, T + 10 * HOUR));
    clock.set(T + 10 * HOUR);
    drop(tap);
    assert!(is_open(&mut t, &dir, &id, T + 20 * HOUR), "the other call still runs");
    clock.set(T + 20 * HOUR);
    drop(plan);
    since::set(0);
    assert!(is_open(&mut t, &dir, &id, T + 20 * HOUR + IDLE_MS - 1));
    assert_eq!(state(&mut t, &dir, &id, T + 20 * HOUR + IDLE_MS), ended("idle_timeout"));
}

#[test]
fn a_session_whose_heartbeat_stops_is_released_within_ten_seconds_by_the_scan() {
    let dir = state_dir("owner-gone");
    let mut t = Fake::new(&[("a", "Booted")]);
    let id = opened(&mut t, &dir, json!({}));
    // The last heartbeat falls anywhere between two scans.
    let last = T + 60_000 + 700;
    let mut scans = Scans::new(T);
    let due = scan_until_due(&dir, &mut scans, T, T + IDLE_MS - 1, |now| {
        if now <= last {
            let at = (now + 700).min(last);
            heartbeat(&dir, &json!({"session": id}), at).expect("beats");
        }
    })
    .expect("released");
    assert!(due > last + 8_000 && due <= last + 10_000, "released {} ms after the last heartbeat", due - last);
    assert_eq!(state(&mut t, &dir, &id, due), ended("owner_lapsed"));
    assert_eq!(t.called("reset").len(), 1);
    let err = heartbeat(&dir, &json!({"session": id}), due + 1).expect_err("over");
    assert!(err.starts_with("session_ended:") && err.contains("owner_lapsed"), "{err}");
    assert!(heartbeat(&dir, &json!({"session": "nosuch"}), due).expect_err("unknown").starts_with("session_ended: no session"));
}

#[test]
fn a_heartbeat_alone_does_not_extend_the_idle_window() {
    let dir = state_dir("beat-idle");
    let mut t = Fake::new(&[("a", "Booted")]);
    let id = opened(&mut t, &dir, json!({}));
    let due = scan_until_due(&dir, &mut Scans::new(T), T, T + HOUR, |now| {
        heartbeat(&dir, &json!({"session": id}), now).expect("beats");
    });
    assert_eq!(due, Some(T + IDLE_MS));
    assert_eq!(state(&mut t, &dir, &id, T + IDLE_MS), ended("idle_timeout"));
}

#[test]
fn a_one_shot_session_needs_no_heartbeat_and_keeps_the_window_it_asked_for() {
    let dir = state_dir("one-shot");
    let mut t = Fake::new(&[("a", "Booted"), ("b", "Booted")]);
    let short = opened(&mut t, &dir, json!({"one_shot": true}));
    assert_eq!(scan_until_due(&dir, &mut Scans::new(T), T, T + HOUR, |_| ()), Some(T + IDLE_MS));
    assert_eq!(state(&mut t, &dir, &short, T + IDLE_MS), ended("idle_timeout"));
    let dir = state_dir("one-shot-long");
    let long = opened(&mut t, &dir, json!({"one_shot": true, "idle_s": 3_600}));
    assert_eq!(scan_until_due(&dir, &mut Scans::new(T), T, T + 2 * HOUR, |_| ()), Some(T + HOUR));
    assert_eq!(state(&mut t, &dir, &long, T + HOUR), ended("idle_timeout"));
}

/// A server that just started gives owners the whole lease and grace, and a host that slept too.
#[test]
fn a_new_or_stalled_scanner_gives_an_owner_time_to_heartbeat() {
    let dir = state_dir("restart");
    let mut t = Fake::new(&[("a", "Booted")]);
    opened(&mut t, &dir, json!({}));
    let store = Store::new(&dir);
    let late = T + 60_000;
    let mut scans = Scans::new(late);
    for at in [late, late + 2_000, late + 8_000] {
        assert_eq!(scans.scan(&store, at, &kept).expect("scans"), Found { open: 1, lapsed: false }, "at {at}");
    }
    assert_eq!(scan_until_due(&dir, &mut scans, late + 10_000, late + 30_000, |_| ()), Some(late + 18_000), "the stall began a new watch");
}

#[test]
fn a_call_that_comes_while_its_session_is_released_is_refused() {
    let dir = state_dir("claimed");
    let mut t = Fake::new(&[("a", "Booted")]);
    let id = opened(&mut t, &dir, json!({}));
    let live = Live::new(&dir);
    let now = || T;
    let ending = live.claim(&id).expect("no call in flight");
    // Another process's scan finds nothing to do, and another thread's call is told.
    assert!(Live::new(&dir).claim(&id).is_none());
    let store = Store::new(&dir);
    assert!(!Scans::new(T + HOUR).scan(&store, T + HOUR, &kept).expect("scans").lapsed);
    let refused = std::thread::scope(|s| s.spawn(|| Live::new(&dir).enter(&id, &|| T, &kept).map(|c| c.is_some())).join().expect("joins"));
    assert!(refused.expect_err("refused").starts_with("session_ended:"));
    // The releaser's own calls carry the owner and pass.
    assert!(live.enter(&id, &now, &kept).expect("passes").is_none());
    drop(ending);
    assert!(live.enter(&id, &now, &kept).expect("enters").is_some());
}

#[test]
fn a_client_may_close_its_session_with_a_call_in_flight() {
    let dir = state_dir("close-busy");
    let mut t = Fake::new(&[("a", "Booted")]);
    let id = opened(&mut t, &dir, json!({}));
    let call = Live::new(&dir).enter(&id, &|| T, &kept).expect("enters");
    let out = close(&mut t, &dir, &json!({"session": id}), T + 1).expect("closes");
    assert_eq!((&out["close_reason"], &out["released"]), (&json!("session_close"), &json!(true)));
    drop(call);
    assert!(Live::new(&dir).enter(&id, &|| T, &kept).expect("nothing kept").is_none(), "its files are gone");
}

/// The device lease is extended by calls, at most once a minute or so, and never by looking.
#[test]
fn a_call_extends_the_device_lease_when_it_would_not_outlast_the_window() {
    let dir = state_dir("lease");
    let mut t = Fake::new(&[("a", "Booted")]);
    let id = opened(&mut t, &dir, json!({}));
    let live = Live::new(&dir);
    let extended = RefCell::new(Vec::new());
    let clock = Cell::new(T);
    let now = || clock.get();
    let keep = |l: &Lease| {
        extended.borrow_mut().push((clock.get(), l.clone()));
        Ok(())
    };
    // A call every 30 s for 10 minutes: 240 s of lease, extended when less than 120 s are left.
    for i in 1..=20 {
        clock.set(T + i * 30_000);
        drop(live.enter(&id, &now, &keep).expect("enters"));
    }
    let at: Vec<u64> = extended.borrow().iter().map(|(at, _)| (at - T) / 1000).collect();
    assert_eq!(at, [150, 300, 450, 600]);
    assert_eq!(extended.borrow()[0].1, Lease { device: "a".into(), owner: owner_of(&id), ttl_ms: 240_000, keep_ms: 120_000 });
    // During one long call the scans do it.
    let _plan = live.enter(&id, &now, &keep).expect("enters");
    extended.borrow_mut().clear();
    clock.set(clock.get() + 121_000);
    live.tend_calls(clock.get(), &keep);
    assert_eq!(extended.borrow().len(), 1);
    // The table keys a simulator by its lowercase UDID; an hour is the most a lease can have.
    let rules = Rules { one_shot: true, idle_ms: HOUR, ..Rules::HEARTBEAT };
    let l = Lease::new("9A3C5F0E-1B2D-4C6E-8F70-123456789ABC", "o", rules);
    assert_eq!((l.device.as_str(), l.ttl_ms, l.keep_ms), ("9a3c5f0e-1b2d-4c6e-8f70-123456789abc", HOUR, HOUR - 60_000));
}

#[test]
fn scans_read_the_store_only_when_it_changed_and_find_nothing_without_one() {
    let dir = state_dir("scan-none");
    let store = Store::new(&dir);
    let mut scans = Scans::new(T);
    assert_eq!(scans.scan(&store, T, &kept).expect("scans"), Found { open: 0, lapsed: false });
    let mut t = Fake::new(&[("a", "Booted")]);
    let id = opened(&mut t, &dir, json!({}));
    assert_eq!(scans.scan(&store, T, &kept).expect("scans").open, 1);
    close(&mut t, &dir, &json!({"session": id}), T).expect("closes");
    assert_eq!(scans.scan(&store, T, &kept).expect("scans").open, 0);
}

/// A session from before these rules has no files and no rules in its record: it gets the hour it
/// could have had, and files to be kept by.
#[test]
fn an_old_session_gets_an_hour_and_files() {
    let dir = state_dir("old");
    let mut t = Fake::new(&[("a", "Booted")]);
    let id = opened(&mut t, &dir, json!({}));
    let live = Live::new(&dir);
    live.remove(&id);
    let path = Store::new(&dir).path;
    let mut record: Value = serde_json::from_str(std::fs::read_to_string(&path).expect("store").trim()).expect("one line");
    record.as_object_mut().expect("object").remove("rules");
    record["expires_at_ms"] = json!(T + 10);
    std::fs::write(&path, format!("{record}\n")).expect("writes");
    assert!(is_open(&mut t, &dir, &id, T + IDLE_MS));
    assert!(live.enter(&id, &|| T + IDLE_MS, &kept).expect("enters").is_some(), "kept by calls from here");
    assert!(is_open(&mut t, &dir, &id, T + HOUR));
    assert_eq!(state(&mut t, &dir, &id, T + IDLE_MS + HOUR), ended("idle_timeout"));
}

#[test]
fn an_owner_that_names_no_session_is_left_alone() {
    let dir = state_dir("names");
    let live = Live::new(&dir);
    for name in ["", "nosuch", "../../etc", "a/b", &"x".repeat(65)] {
        assert!(live.enter(name, &|| T, &kept).expect("passes").is_none(), "{name}");
        assert!(live.seen(name).is_none() && !live.heartbeat(name, T) && live.claim(name).is_none());
    }
}

/// A call through the method table that carries a session's owner is a call in the session,
/// whatever it answers; a heartbeat isn't.
#[test]
fn the_method_table_notes_a_sessions_calls() {
    let state = crate::isolate_for_tests();
    let live = Live::new(&state);
    live.start("tablecall", &Lease::new("nosuch-device", &owner_of("tablecall"), Rules::HEARTBEAT), T).expect("starts");
    let mut s = crate::methods::Session::default();
    let _ = crate::methods::call(&mut s, "session_heartbeat", &json!({"session": "tablecall"})).expect("beats");
    let seen = live.seen("tablecall").expect("files");
    assert!(seen.call_ms == T && seen.heartbeat_ms > T, "{seen:?}");
    let _ = crate::methods::call(&mut s, "home", &json!({"device": "nosuch-device", "owner": owner_of("tablecall")}));
    assert!(live.seen("tablecall").expect("files").call_ms > T);
    live.remove("tablecall");
}

/// The other process of the test below: it has a call in flight until it is killed.
#[cfg(unix)]
#[test]
fn call_holder_child() {
    let (Some(dir), Ok(id)) = (std::env::var_os("SIMEE_TEST_CALL_DIR"), std::env::var("SIMEE_TEST_CALL_SESSION")) else { return };
    let live = Live::new(Path::new(&dir));
    let _call = live.enter(&id, &|| T + 60_000, &kept).expect("enters").expect("a session's call");
    std::fs::write(Path::new(&dir).join("ready"), b"").expect("ready");
    loop {
        std::thread::park();
    }
}

/// Two processes share the files: this one sees the other's call, and its end when it is killed.
#[cfg(unix)]
#[test]
fn a_process_killed_during_a_call_leaves_none_in_flight() {
    let dir = state_dir("killed");
    let mut t = Fake::new(&[("a", "Booted")]);
    let id = opened(&mut t, &dir, json!({}));
    let mut child = std::process::Command::new(std::env::current_exe().expect("this binary"))
        .args(["--exact", "session_broker::tests::liveness::call_holder_child", "--nocapture"])
        .env("SIMEE_TEST_CALL_DIR", &*dir)
        .env("SIMEE_TEST_CALL_SESSION", &id)
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("starts");
    let asked = std::time::Instant::now();
    while !dir.join("ready").exists() && asked.elapsed().as_secs() < 30 {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let during = is_open(&mut t, &dir, &id, T + 10 * HOUR);
    child.kill().expect("killed");
    child.wait().expect("reaped");
    assert!(during, "its call is in flight");
    // The window runs from the last date the dead process gave its call.
    assert!(is_open(&mut t, &dir, &id, T + 60_000 + IDLE_MS - 1));
    assert_eq!(state(&mut t, &dir, &id, T + 60_000 + IDLE_MS), ended("idle_timeout"));
}

/// #5462: a client that asked for a short grace gives its device back in seconds when it is killed.
#[test]
fn a_session_with_a_short_grace_is_freed_soon_after_its_last_heartbeat() {
    let dir = state_dir("short-grace");
    let mut t = Fake::new(&[("a", "Booted")]);
    let id = opened(&mut t, &dir, json!({"owner_gone_s": 4, "idle_s": 60}));
    let mut scans = Scans::new(T);
    let due = scan_until_due(&dir, &mut scans, T, T + HOUR, |now| {
        if now <= T + 20_000 {
            heartbeat(&dir, &json!({"session": id}), now).expect("beats");
        }
    });
    assert_eq!(due, Some(T + 20_000 + 6_000));
    assert_eq!(state(&mut t, &dir, &id, T + 26_000), ended("owner_lapsed"));
    // The lease under a very short idle window still outlives the pace it is extended at.
    let l = Lease::new("a", "o", Rules { idle_ms: 5_000, ..Rules::HEARTBEAT });
    assert_eq!((l.ttl_ms, l.keep_ms), (120_000, 60_000));
}
