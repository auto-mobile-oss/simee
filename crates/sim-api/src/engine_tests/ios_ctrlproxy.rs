//! `simee-api-engine`'s `ios::ctrlproxy::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use sim_api_engine::ios::ctrlproxy::*;
    pub(super) use std::fs::{File, OpenOptions};
    pub(super) use std::io::{Read, Write};
    pub(super) use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
    pub(super) use std::os::unix::process::CommandExt as _;
    pub(super) use std::path::{Path, PathBuf};
    pub(super) use std::process::{Child, Command, Stdio};
    pub(super) use std::sync::Arc;
    pub(super) use std::sync::atomic::{AtomicBool, Ordering};
    pub(super) use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_core::ctrlproxy::ios::{self as runner, Action, Health, Record};
    pub(super) use sim_core::device::DeviceState;
    pub(super) use sim_core::platform::Platform;
    pub(super) use sim_coresim::Device;
    pub(super) use sim_api_engine::ios::{Session, simctl_for, simctl_found};
    pub(super) use crate::params::{err, str_param};
}
use of_source::*;


#[test]
fn parameters_are_checked_before_anything_runs() {
    let c = parse(&json!({"device": "d"})).expect("status");
    assert_eq!((c.action, c.port, c.timeout), (Action::Status, None, START_WAIT));
    let e = parse(&json!({"action": "start"})).expect_err("no xctestrun");
    assert!(e.contains("needs `xctestrun`"), "{e}");
    let e = parse(&json!({"action": "install"})).expect_err("no xctestrun");
    assert!(e.contains("scripts/ondevice-build.sh ios"), "{e}");
    let c = parse(&json!({"action": "start", "xctestrun": "/x.xctestrun", "port": 9000, "timeout_ms": 999_999_999})).expect("start");
    assert_eq!((c.port, c.timeout), (Some(9000), START_MAX), "the wait is capped");
    for bad in [json!({"port": 0}), json!({"port": 70000}), json!({"port": "x"}), json!({"timeout_ms": 0}), json!({"action": "go"})] {
        assert!(parse(&bad).is_err(), "{bad}");
    }
    assert!(parse(&json!({"action": "stop", "bundle_id": "a"})).expect_err("start only").contains("action: start"));
    assert!(parse(&json!({"action": "stop", "port": null})).is_ok(), "a null is left out");
}

#[test]
fn ctrlproxy_has_both_paths_on_android_and_ios() {
    assert_eq!(crate::methods::platforms("ctrlproxy"), &[Platform::Android, Platform::Ios]);
    assert_eq!(
        crate::backend::help("ctrlproxy"),
        Some(json!({"android": {"native": "all", "stock": "all"}, "ios": {"native": "all", "stock": "all"}}))
    );
}

/// The paths agree on what they read: only the pid, the time waited and the log differ.
#[test]
fn parity_leaves_out_only_what_each_run_makes_anew() {
    let ignored = crate::backend::parity_ignored("ctrlproxy");
    for f in ["pid", "waited_ms", "log", "probe_port"] {
        assert!(ignored.contains(&f), "{f}");
    }
    for f in ["running", "port", "installed", "device_id", "runner_bundle_id", "adopted"] {
        assert!(!ignored.contains(&f), "{f} must agree");
    }
}

#[test]
fn a_runner_is_found_by_its_health_on_the_loopback() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    let port = listener.local_addr().expect("addr").port();
    assert!(!port_free(port), "a listening port is held");
    let server = std::thread::spawn(move || {
        // `port_free`'s connection, then the two probes.
        for _ in 0..3 {
            let (mut s, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 512];
            let _ = s.read(&mut buf);
            let body = format!("{{\"deviceId\":\"ABC\",\"port\":{port},\"status\":\"ok\"}}");
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        }
    });
    let h = probe(port).expect("health");
    assert!(h.serves("abc") && !h.serves("XYZ"), "{h:?}");
    assert_eq!(h.port, Some(port));
    assert!(probe(port).is_some());
    server.join().expect("server");
    assert!(probe(port).is_none(), "nothing listens any more");
}

fn record(pid: u32, port: u16) -> Record {
    Record {
        pid,
        port,
        xctestrun: "/b/simee-ctrlproxy-U.xctestrun".into(),
        log: "/s/U.log".into(),
        runner_bundle_id: "r".into(),
        host_bundle_id: None,
        started_ms: now_ms(),
        ready: false,
    }
}

/// A live pid that isn't the record's xcodebuild (this test, pid 1) is no runner, so nothing
/// signals it.
#[test]
fn a_pid_that_isnt_the_records_xcodebuild_is_no_runner() {
    for pid in [std::process::id(), 1, 0, u32::MAX] {
        assert!(!alive(&record(pid, 8765)), "{pid}");
    }
}

/// Two devices starting at once (#2458 review): each picks its port while nothing listens yet
/// (`free` says every port is free, as before either runner binds), and the reservation still
/// gives them two ports, because the second reads the first's record before it picks.
#[test]
fn two_devices_starting_at_once_get_two_ports() {
    let scratch = sim_core::scratch::Scratch::new("simee-ctrlproxy-ports");
    let dir = PathBuf::from(&scratch);
    let start = |udid: &'static str, dir: PathBuf| {
        std::thread::spawn(move || {
            let files = Files { dir, udid: udid.to_owned() };
            let (rec, ()) = reserve(
                &files,
                None,
                |_| true,
                |_| true,
                |port| {
                    // A spawn takes a while; the other start runs meanwhile.
                    std::thread::sleep(Duration::from_millis(200));
                    let rec = Record { port, ..record(1, port) };
                    files.save(&rec)?;
                    Ok((rec, ()))
                },
            )
            .expect("reserved");
            rec.port
        })
    };
    let (a, b) = (start("A", dir.clone()), start("B", dir.clone()));
    let mut ports = [a.join().expect("a"), b.join().expect("b")];
    ports.sort_unstable();
    assert_eq!(ports, [runner::FIRST_PORT, runner::FIRST_PORT + 1]);
    // A dead runner's record holds no port: the next start takes the first one again.
    let files = Files { dir: dir.clone(), udid: "C".into() };
    let (rec, ()) = reserve(&files, None, |_| true, |_| false, |port| Ok((record(1, port), ()))).expect("reserved");
    assert_eq!(rec.port, runner::FIRST_PORT);
    // A port asked for that a live runner of another device has is refused.
    let e = reserve(&files, Some(runner::FIRST_PORT + 1), |_| true, |_| true, |port| Ok((record(1, port), ()))).expect_err("taken");
    assert!(e.contains("another device"), "{e}");
}

/// A start no longer holds the device for its wait: a stop takes the lock at once, and the
/// start sees its record gone.
#[test]
fn a_device_lock_is_bounded_and_a_stop_ends_a_waiting_start() {
    let scratch = sim_core::scratch::Scratch::new("simee-ctrlproxy-lock");
    let files = Files { dir: PathBuf::from(&scratch), udid: "U".into() };
    let held = files.lock().expect("lock");
    let e = lock_file(&files.path("lock"), Duration::from_millis(300), "a start").expect_err("held");
    assert!(e.contains("a start held"), "{e}");
    drop(held);
    let rec = record(4242, 8765);
    files.save(&rec).expect("saved");
    assert!(files.still(4242));
    files.forget(&rec);
    assert!(!files.still(4242), "the waiting start sees it was stopped");
}

#[test]
fn the_records_files_are_per_device() {
    let f = Files { dir: PathBuf::from("/s/ctrlproxy"), udid: "U".into() };
    assert_eq!(f.path("json"), PathBuf::from("/s/ctrlproxy/U.json"));
    assert_eq!(f.path("lock"), PathBuf::from("/s/ctrlproxy/U.lock"));
    assert_eq!(ws_url(8765), "ws://127.0.0.1:8765/ws");
}
