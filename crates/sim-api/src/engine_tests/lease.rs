//! `simee-api-engine`'s `lease::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use crate::device_queue::{self, Ticket};
    pub(super) use crate::params::str_param;
    pub(super) use crate::session::Session;
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_api_engine::lease::*;
    pub(super) use sim_core::device_lease::{self, Caller, ConnId, Holder, Leases};
    pub(super) use sim_core::device_lease_store::{Store, UpdateError, now_ms};
    pub(super) use std::cell::Cell;
    pub(super) use std::collections::{BTreeMap, HashSet};
    pub(super) use std::sync::atomic::{AtomicU32, Ordering};
    pub(super) use std::sync::{Mutex, OnceLock};
}
use of_source::*;

use crate::table::call;
use std::time::Duration;

/// A device id that resolves with no lookup (a simulator's UDID), one per test: the lease
/// table is the process's, and tests run side by side.
fn udid(n: u8) -> String {
    format!("00000000-0000-4000-8000-0000000000{n:02}")
}

fn lease(s: &mut Session, device: &str, action: &str, owner: &str) -> Result<Value, String> {
    call(s, "device_lease", &json!({"device": device, "action": action, "owner": owner, "ttl_s": 30}))
}

/// What a tap on `device` answers: the gate's refusal, or (with no simulator here) its own error.
fn tap(s: &mut Session, device: &str, owner: Option<&str>) -> String {
    let mut p = json!({"device": device, "x": 1, "y": 1});
    if let Some(o) = owner {
        p["owner"] = json!(o);
    }
    call(s, "tap", &p).expect_err("no simulator on this host")
}

#[test]
fn a_device_nobody_leased_refuses_no_one() {
    let d = udid(1);
    let mut s = Session::default();
    assert!(!tap(&mut s, &d, None).contains("device_owned_by_other"));
    let status = call(&mut s, "device_lease", &json!({"device": d})).expect("status");
    assert_eq!((status["held"].clone(), status["holder"].clone()), (json!(false), Value::Null));
}

#[test]
fn a_lease_refuses_mutations_from_other_owners_and_naming_the_holder() {
    let d = udid(2);
    let (mut a, mut b) = (Session::default(), Session::default());
    let got = lease(&mut a, &d, "acquire", "alice").expect("acquire");
    assert_eq!((got["held"].clone(), got["holder"]["owner"].clone()), (json!(true), json!("alice")));
    // Another session, no owner, and another owner: refused with the holder's name.
    for owner in [None, Some("bob")] {
        let e = tap(&mut b, &d, owner);
        assert!(e.starts_with("device_owned_by_other:") && e.contains("`alice`") && e.contains("expires in"), "{e}");
    }
    // The holder, by owner, and reads, pass the gate.
    assert!(!tap(&mut b, &d, Some("alice")).contains("device_owned_by_other"));
    let e = call(&mut b, "info", &json!({"device": d})).expect_err("no simulator on this host");
    assert!(!e.contains("device_owned_by_other"), "{e}");
    // Another owner can't take it, can't release or renew it, and can read its status.
    assert!(lease(&mut b, &d, "acquire", "bob").expect_err("held").contains("`alice`"));
    assert!(lease(&mut b, &d, "release", "bob").expect_err("not bob's").starts_with("device_owned_by_other"));
    assert!(lease(&mut b, &d, "renew", "bob").is_err());
    let status = call(&mut b, "device_lease", &json!({"device": d})).expect("status");
    assert_eq!(status["holder"]["owner"], "alice");
    // Released, it refuses nobody.
    assert_eq!(lease(&mut a, &d, "release", "alice").expect("release")["released"], true);
    assert!(!tap(&mut b, &d, None).contains("device_owned_by_other"));
}

/// `reset` with no `action` (a status read), and `appearance` and `content_size` with no value, read the device, so
/// another owner's lease doesn't refuse them; `reset apply` and `appearance dark` it still does (#4207).
#[test]
fn a_lease_lets_the_status_reads_of_reset_and_appearance_through() {
    let d = udid(21);
    let (mut a, mut b) = (Session::default(), Session::default());
    lease(&mut a, &d, "acquire", "alice").expect("acquire");
    for (method, params) in [
        ("reset", json!({"device": d})),
        ("reset", json!({"device": d, "action": "status"})),
        ("appearance", json!({"device": d})),
        ("content_size", json!({"device": d})),
    ] {
        let e = call(&mut b, method, &params).expect_err("no simulator on this host");
        assert!(!e.contains("device_owned_by_other"), "{method}: {e}");
    }
    for (method, params) in [
        ("reset", json!({"device": d, "action": "apply"})),
        ("appearance", json!({"device": d, "mode": "dark"})),
        ("appearance", json!({"device": d, "follow_host": true})),
        ("content_size", json!({"device": d, "size": "large"})),
    ] {
        let e = call(&mut b, method, &params).expect_err("held");
        assert!(e.starts_with("device_owned_by_other:"), "{method}: {e}");
    }
    lease(&mut a, &d, "release", "alice").expect("release");
}

#[test]
fn force_takes_the_device_over() {
    let d = udid(3);
    let (mut a, mut b) = (Session::default(), Session::default());
    lease(&mut a, &d, "acquire", "alice").expect("acquire");
    let forced = lease(&mut b, &d, "force", "bob").expect("force");
    assert_eq!((forced["holder"]["owner"].clone(), forced["previous"]["owner"].clone()), (json!("bob"), json!("alice")));
    assert!(tap(&mut a, &d, Some("alice")).starts_with("device_owned_by_other:"));
    assert!(!tap(&mut b, &d, Some("bob")).contains("device_owned_by_other"));
    lease(&mut b, &d, "release", "bob").expect("release");
}

#[test]
fn a_lease_ends_at_its_ttl() {
    let d = udid(4);
    let (mut a, mut b) = (Session::default(), Session::default());
    call(&mut a, "device_lease", &json!({"device": d, "action": "acquire", "owner": "alice", "ttl_s": 0.05})).expect("acquire");
    assert!(tap(&mut b, &d, None).starts_with("device_owned_by_other:"));
    std::thread::sleep(Duration::from_millis(120));
    assert!(!tap(&mut b, &d, None).contains("device_owned_by_other"));
    assert_eq!(call(&mut b, "device_lease", &json!({"device": d})).expect("status")["held"], false);
}

/// A session whose Android side has no AVDs and no running emulators, whatever this host has:
/// names and `booted` resolve against the fake simulators alone.
fn no_avds(root: &std::path::Path) -> Session {
    let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: None, avd_home: root.join("avd") });
    android.running_dir = Some(root.join("running"));
    Session::with_android(android)
}

fn simulator(udid: &str, name: &str) -> sim_core::device::DeviceInfo {
    sim_core::device::DeviceInfo {
        udid: udid.to_owned(),
        name: name.to_owned(),
        state: sim_core::device::DeviceState::Booted,
        runtime_id: "com.apple.CoreSimulator.SimRuntime.iOS-18-0".into(),
        device_type_id: "com.apple.CoreSimulator.SimDeviceType.iPhone-16".into(),
        available: true,
        platform: sim_core::platform::Platform::Ios,
        form_factor: None,
        sub_platform: None,
        runner: None,
        physical: false,
    }
}

/// A lease taken by a simulator's name holds against a call naming it by UDID, `booted` or the
/// UDID in another case, and the other way round.
#[test]
fn an_ios_lease_holds_whatever_name_reaches_the_simulator() {
    let d = udid(10);
    SIMULATORS.with(|s| *s.borrow_mut() = vec![simulator(&d.to_uppercase(), "Lease Phone")]);
    let root = sim_core::scratch::Scratch::new("sa-lease-noavd");
    let (mut a, mut b) = (no_avds(&root), no_avds(&root));
    let got = lease(&mut a, "Lease Phone", "acquire", "alice").expect("acquire by name");
    assert_eq!(got["device"], json!(d));
    for query in [d.clone(), d.to_uppercase(), "booted".to_owned(), "Lease Phone".to_owned()] {
        let e = tap(&mut b, &query, None);
        assert!(e.starts_with("device_owned_by_other:"), "{query}: {e}");
    }
    assert!(!tap(&mut b, &d, Some("alice")).contains("device_owned_by_other"));
    // Taken by UDID, refused by name.
    lease(&mut a, &d, "release", "alice").expect("release");
    lease(&mut a, &d, "acquire", "alice").expect("acquire by udid");
    assert!(tap(&mut b, "Lease Phone", None).starts_with("device_owned_by_other:"));
    lease(&mut a, &d, "release", "alice").expect("release");
}

/// The owner that named the holder is not a parameter of the method it reaches: `reclaim`
/// (strict about its keys) still runs, and a nested call inside an admitted call isn't refused.
#[test]
fn owner_is_stripped_after_the_gate_reads_it() {
    let p = json!({"device": "x", "owner": "ci"});
    assert_eq!(*without_owner("tap", &p), json!({"device": "x"}));
    for takes_one in ["device_lease", "session_open", "sessions"] {
        assert_eq!(*without_owner(takes_one, &p), p);
    }
    let e = call(&mut Session::default(), "reclaim", &json!({"owner": "ci"})).err().unwrap_or_default();
    assert!(!e.contains("owner"), "{e}");
}

/// A call made inside an admitted one, and one a player thread sends for it, skip the gate.
#[test]
fn calls_inside_an_admitted_call_are_not_refused() {
    let d = udid(11);
    let (mut a, mut b) = (Session::default(), Session::default());
    lease(&mut a, &d, "acquire", "alice").expect("acquire");
    let p = json!({"device": d, "x": 1, "y": 1});
    assert!(admit(&mut b, "tap", &p).is_err());
    let _outer = admit(&mut a, "location", &json!({"device": d, "owner": "alice", "latitude": 1, "longitude": 1})).expect("holder");
    assert!(admit(&mut b, "tap", &p).is_ok(), "a nested call is authorized by the outer one");
    std::thread::scope(|scope| {
        scope.spawn(|| {
            assert!(admit(&mut Session::default(), "tap", &p).is_err());
            trusted(|| assert!(admit(&mut Session::default(), "tap", &p).is_ok()));
        });
    });
}

/// Only the short input methods queue: a long-running or streaming one never holds a device's turn.
#[test]
fn only_input_methods_are_ordered() {
    crate::table::register_table();
    for m in ORDERED {
        assert_eq!(crate::catalog::group(m), Some(crate::catalog::Group::Input), "{m}");
        assert!(takes_device(m), "{m}");
    }
    let d = udid(12);
    let mut s = Session::default();
    let held = admit(&mut s, "tap", &json!({"device": d})).expect("tap");
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut other = Session::default();
            for m in ["exec", "spawn", "install", "fault", "startup_time", "scene_play", "db_exec", "app_import", "method_trace"] {
                drop(admit(&mut other, m, &json!({"device": d})).unwrap_or_else(|e| panic!("{m} waited: {e}")));
            }
        });
    });
    drop(held);
}

#[test]
fn parameters_are_checked() {
    let d = udid(5);
    let mut s = Session::default();
    assert!(call(&mut s, "device_lease", &json!({"device": d, "action": "acquire"})).expect_err("owner").contains("needs `owner`"));
    assert!(
        call(&mut s, "device_lease", &json!({"device": d, "action": "grab", "owner": "a"})).expect_err("action").contains("unknown action")
    );
    assert!(call(&mut s, "device_lease", &json!({"device": d, "action": "acquire", "owner": "a", "ttl_s": 0})).is_err());
    assert!(call(&mut s, "device_lease", &json!({"device": d, "action": "acquire", "owner": "a", "ttl_s": 99999})).is_err());
    // Observers need a connection of their own.
    assert!(
        call(&mut s, "device_lease", &json!({"device": d, "action": "observe"})).expect_err("no connection").contains("socket connection")
    );
}

#[test]
fn a_method_without_a_device_is_never_gated() {
    crate::table::register_table();
    assert!(!takes_device("prototype_export"), "it reads and writes only the host");
    assert!(!takes_device("farm_ceiling") && !takes_device("create") && !takes_device("devices"));
    assert!(takes_device("tap") && takes_device("boot") && takes_device("device_lease"));
}

/// A mutating call holds its device's turn until it ends; a call it makes itself passes, one
/// from elsewhere waits, and a read never does.
#[test]
fn a_mutating_call_holds_its_devices_turn() {
    crate::table::register_table();
    let d = udid(8);
    let p = json!({"device": d, "x": 1, "y": 1});
    let mut s = Session::default();
    let outer = admit(&mut s, "tap", &p).expect("first");
    // A call made from inside it (the same thread) passes; so does a read, anywhere.
    let inner = admit(&mut s, "tap", &p).expect("re-entrant");
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let mut other = Session::default();
                drop(admit(&mut other, "info", &json!({"device": d})).expect("a read doesn't wait"));
                let waiting = device_queue::QUEUE.enter(&d, Duration::from_millis(50)).map(drop);
                assert!(waiting.expect_err("held by the first call").starts_with("device_busy"));
            })
            .join()
            .expect("thread");
    });
    drop((inner, outer));
    drop(admit(&mut s, "tap", &p).expect("free again"));
}

/// Two clients of one server, over its socket: the lease of one connection refuses the other,
/// an observer reads but doesn't mutate, naming the owner acts as the holder, and the
/// holder's closing the connection frees the device.
#[test]
fn two_clients_of_one_server_share_one_lease_table() {
    let d = udid(6);
    let path = crate::transport::test_endpoint(&format!("simee-lease-test-{}.sock", std::process::id()));
    crate::serve_in_background(path.clone()).expect("bind");
    let mut a = crate::Client::connect(&path).expect("a");
    let mut b = crate::Client::connect(&path).expect("b");
    a.call("device_lease", &json!({"device": d, "action": "acquire", "owner": "alice"})).expect("acquire");
    // The holder's own connection needs no owner; the other is refused naming the holder.
    let mine = a.call("tap", &json!({"device": d, "x": 1, "y": 1})).expect_err("no simulator");
    assert!(!mine.contains("device_owned_by_other"), "{mine}");
    let theirs = b.call("tap", &json!({"device": d, "x": 1, "y": 1})).expect_err("refused");
    assert!(theirs.starts_with("device_owned_by_other:") && theirs.contains("`alice`"), "{theirs}");
    // A read from the other client passes; an observer's mutation says it's read-only.
    let read = b.call("info", &json!({"device": d})).expect_err("no simulator");
    assert!(!read.contains("device_owned_by_other"), "{read}");
    let seen = b.call("device_lease", &json!({"device": d, "action": "observe"})).expect("observe");
    assert_eq!((seen["observers"].clone(), seen["observing"].clone()), (json!(1), json!(true)));
    let observed = b.call("tap", &json!({"device": d, "x": 1, "y": 1})).expect_err("read only");
    assert!(observed.starts_with("device_observer_read_only:"), "{observed}");
    let by_name = b.call("tap", &json!({"device": d, "x": 1, "y": 1, "owner": "alice"})).expect_err("no simulator");
    assert!(!by_name.contains("device_owned_by_other") && !by_name.contains("read_only"), "{by_name}");
    // The holder's connection closing ends its lease.
    drop(a);
    let mut freed = String::new();
    for _ in 0..200 {
        freed = b.call("tap", &json!({"device": d, "x": 1, "y": 1})).expect_err("no simulator");
        if !freed.starts_with("device_") {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(!freed.starts_with("device_"), "the closed connection's lease still held: {freed}");
    drop(b);
    std::fs::remove_file(path).ok();
}

/// A lease taken with `persist` outlives its connection, until its ttl or a release.
#[test]
fn a_persistent_lease_outlives_its_connection() {
    let d = udid(7);
    let path = crate::transport::test_endpoint(&format!("simee-lease-persist-{}.sock", std::process::id()));
    crate::serve_in_background(path.clone()).expect("bind");
    {
        let mut a = crate::Client::connect(&path).expect("a");
        a.call("device_lease", &json!({"device": d, "action": "acquire", "owner": "ci", "persist": true})).expect("acquire");
    }
    std::thread::sleep(Duration::from_millis(200));
    let mut b = crate::Client::connect(&path).expect("b");
    let e = b.call("tap", &json!({"device": d, "x": 1, "y": 1})).expect_err("refused");
    assert!(e.starts_with("device_owned_by_other:") && e.contains("`ci`"), "{e}");
    b.call("device_lease", &json!({"device": d, "action": "release", "owner": "ci"})).expect("release");
    std::fs::remove_file(path).ok();
}

/// The multi-client run (#2461): three socket clients and an in-process session (what the
/// desktop and an in-process MCP server are) on one device share the process's one table: take,
/// renew, refuse, expire, force, and the turn a mutating call holds.
#[test]
fn many_clients_share_one_table_through_lease_renew_expiry_force_and_serialization() {
    let d = udid(9);
    let path = crate::transport::test_endpoint(&format!("simee-lease-e2e-{}.sock", std::process::id()));
    crate::serve_in_background(path.clone()).expect("bind");
    let (mut a, mut b, mut c) =
        (crate::Client::connect(&path).expect("a"), crate::Client::connect(&path).expect("b"), crate::Client::connect(&path).expect("c"));
    let mut local = Session::default();
    let tap = json!({"device": d, "x": 1, "y": 1});
    let refused = |e: &str, who: &str| e.starts_with("device_owned_by_other:") && e.contains(&format!("`{who}`"));

    // A takes a short lease; every other client, socket or in-process, is refused naming A.
    let got = a.call("device_lease", &json!({"device": d, "action": "acquire", "owner": "alice", "ttl_s": 2})).expect("acquire");
    assert_eq!(got["holder"]["owner"], "alice");
    let e = b.call("tap", &tap).expect_err("refused");
    assert!(refused(&e, "alice"), "{e}");
    let e = call(&mut local, "tap", &tap).expect_err("the in-process session is refused too");
    assert!(refused(&e, "alice"), "{e}");
    // The lease table is one: the in-process session reads the holder a socket client took.
    let seen = call(&mut local, "device_lease", &json!({"device": d})).expect("status");
    assert_eq!(seen["holder"]["owner"], "alice");
    // Another owner can neither take, renew nor release it.
    for action in ["acquire", "renew", "release"] {
        let e = c.call("device_lease", &json!({"device": d, "action": action, "owner": "carol"})).expect_err(action);
        assert!(refused(&e, "alice"), "{action}: {e}");
    }
    // A renews it for a long time, past the first ttl, so it is still A's.
    a.call("device_lease", &json!({"device": d, "action": "renew", "owner": "alice", "ttl_s": 30})).expect("renew");
    std::thread::sleep(Duration::from_millis(2500));
    let e = b.call("tap", &tap).expect_err("still leased");
    assert!(refused(&e, "alice"), "{e}");

    // B forces it over; A is refused, naming B.
    let forced = b.call("device_lease", &json!({"device": d, "action": "force", "owner": "bob", "ttl_s": 1})).expect("force");
    assert_eq!(forced["previous"]["owner"], "alice");
    let e = a.call("tap", &tap).expect_err("refused");
    assert!(refused(&e, "bob"), "{e}");
    // B's lease lapses at its ttl with no timer: the next call finds the device free.
    std::thread::sleep(Duration::from_millis(1500));
    let e = a.call("tap", &tap).expect_err("no simulator on this host");
    assert!(!e.starts_with("device_"), "{e}");
    let e = call(&mut local, "tap", &tap).expect_err("no simulator on this host");
    assert!(!e.starts_with("device_"), "{e}");

    // Serialization: while one call holds the device's turn, a tap from each of two clients
    // waits (neither answers), and both run once it ends.
    let mut s = Session::default();
    let turn = admit(&mut s, "tap", &tap).expect("the first call's turn");
    let (tx, rx) = std::sync::mpsc::channel();
    let waiters: Vec<_> = [a, b]
        .into_iter()
        .enumerate()
        .map(|(i, mut client)| {
            let (tx, tap) = (tx.clone(), tap.clone());
            std::thread::spawn(move || {
                let r = client.call("tap", &tap);
                tx.send(i).expect("send");
                r
            })
        })
        .collect();
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "a tap ran while another held the device");
    drop(turn);
    for w in waiters {
        let e = w.join().expect("thread").expect_err("no simulator on this host");
        assert!(!e.starts_with("device_"), "{e}");
    }
    drop(c);
    std::fs::remove_file(path).ok();
}

/// Makes this test's thread use the shared table in `dir`.
fn share(dir: &std::path::Path) {
    TEST_STORE.with(|t| t.set(Some(Box::leak(Box::new(Store::new(dir))))));
}

/// The other process of the cross-process test: a `simee serve` stand-in that takes a lease on
/// its connection and holds it until it is killed.
#[test]
fn lease_holder_child() {
    let Ok(dir) = std::env::var("SIMEE_LEASE_CHILD_DIR") else { return };
    let dir = std::path::PathBuf::from(dir);
    share(&dir);
    let mut s = Session::default();
    s.lease.bind();
    call(&mut s, "device_lease", &json!({"device": udid(20), "action": "acquire", "owner": "server", "ttl_s": 300})).expect("acquire");
    std::fs::write(dir.join("ready"), "").expect("ready");
    std::thread::sleep(Duration::from_secs(120));
}

/// Two processes, one lease (#3334): a `simee serve` stand-in holds it, and an in-process
/// session is refused naming the holder, can't renew or release it, and takes it over with
/// `force`; when the holder crashes, its lease is gone with it.
#[test]
fn two_processes_share_one_lease() {
    if std::env::var_os("SIMEE_LEASE_CHILD_DIR").is_some() {
        return;
    }
    let dir = sim_core::scratch::Scratch::new("sa-lease-procs");
    share(dir.path());
    let spawn = || {
        std::process::Command::new(std::env::current_exe().expect("exe"))
            .args(["--exact", "engine_tests::lease::lease_holder_child", "--test-threads=1"])
            .env("SIMEE_LEASE_CHILD_DIR", dir.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn")
    };
    let wait_ready = || {
        let ready = dir.path().join("ready");
        for _ in 0..2000 {
            if ready.exists() {
                return std::fs::remove_file(ready).expect("clear");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the other process never took its lease");
    };
    let d = udid(20);
    let mut server = spawn();
    wait_ready();
    let mut mine = Session::default();
    let refused = |e: String| e.starts_with("device_owned_by_other:") && e.contains("`server`");
    assert!(refused(lease(&mut mine, &d, "acquire", "desktop").expect_err("held")));
    assert!(refused(tap(&mut mine, &d, None)));
    assert!(refused(lease(&mut mine, &d, "renew", "desktop").expect_err("not the holder")));
    assert!(refused(lease(&mut mine, &d, "release", "desktop").expect_err("not the holder")));
    assert_eq!(call(&mut mine, "device_lease", &json!({"device": d})).expect("status")["holder"]["owner"], "server");
    // Forced over, the other process's owner is the one refused.
    let forced = lease(&mut mine, &d, "force", "desktop").expect("force");
    assert_eq!(forced["previous"]["owner"], "server");
    assert!(lease(&mut mine, &d, "release", "desktop").is_ok());
    // A crashed holder (killed, so it closes nothing) frees its lease.
    server.kill().expect("kill");
    server.wait().expect("wait");
    std::fs::remove_file(dir.path().join("ready")).ok();
    let mut server = spawn();
    wait_ready();
    assert!(refused(lease(&mut mine, &d, "acquire", "desktop").expect_err("held")));
    server.kill().expect("kill");
    server.wait().expect("wait");
    lease(&mut mine, &d, "acquire", "desktop").expect("the dead process's lease is gone");
    lease(&mut mine, &d, "release", "desktop").expect("release");
    TEST_STORE.with(|t| t.set(None));
}

/// With no lease held anywhere, the gate reads no file but one `stat`; a store that can't be
/// used (a file where its directory should be) leaves the process its own table.
#[test]
fn an_unusable_shared_table_falls_back_to_the_process_table() {
    let dir = sim_core::scratch::Scratch::new("sa-lease-fallback");
    let blocked = dir.path().join("leases");
    std::fs::write(&blocked, "a file, not a directory").expect("write");
    share(&blocked);
    let d = udid(21);
    let (mut a, mut b) = (Session::default(), Session::default());
    lease(&mut a, &d, "acquire", "alice").expect("acquire");
    assert!(lease(&mut b, &d, "acquire", "bob").expect_err("held").contains("`alice`"));
    lease(&mut a, &d, "release", "alice").expect("release");
    TEST_STORE.with(|t| t.set(None));
}

/// A shared table that can't take a write never reports the change as made.
#[cfg(unix)]
#[test]
fn a_lease_the_table_cannot_record_is_not_reported_held() {
    use std::os::unix::fs::PermissionsExt;
    let dir = sim_core::scratch::Scratch::new("sa-lease-readonly");
    share(dir.path());
    let d = udid(22);
    let mut s = Session::default();
    lease(&mut s, &d, "acquire", "alice").expect("acquire");
    lease(&mut s, &d, "release", "alice").expect("release");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).expect("chmod");
    let writable = std::fs::File::create(dir.path().join("probe")).is_ok();
    let r = lease(&mut s, &d, "acquire", "alice");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("chmod back");
    TEST_STORE.with(|t| t.set(None));
    if !writable {
        let e = r.expect_err("not recorded, so not held");
        assert!(e.starts_with("lease_table_unavailable:"), "{e}");
    }
}
