//! Ctrl-C on a unix host stops the steps too: each runs in a process group of its own, which the
//! terminal's signal never reaches, so xtask passes it on.
#![cfg(unix)]

use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn sigint_stops_xtask_and_the_running_steps_with_130() {
    let dir = std::env::temp_dir().join(format!("xtask-sigint-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let pid_file = dir.join("grandchild.pid");
    let mut xtask = Command::new(env!("CARGO_BIN_EXE_xtask")).arg("bound-probe").arg(&pid_file).spawn().expect("spawn xtask");
    let deadline = Instant::now() + Duration::from_secs(30);
    let grandchild: i32 = loop {
        if let Some(pid) = std::fs::read_to_string(&pid_file).ok().and_then(|t| t.trim().parse().ok()) {
            break pid;
        }
        assert!(Instant::now() < deadline, "the step never started");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(!gone(grandchild), "the grandchild should be running");
    // Let the handler thread be installed (it is before the step starts, so this is already true).
    let pid = rustix::process::Pid::from_raw(i32::try_from(xtask.id()).expect("pid")).expect("pid");
    rustix::process::kill_process(pid, rustix::process::Signal::INT).expect("SIGINT");
    let status = xtask.wait().expect("xtask exits");
    assert_eq!(status.code(), Some(130));
    std::thread::sleep(Duration::from_millis(200));
    assert!(gone(grandchild), "the step's grandchild {grandchild} outlived xtask");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Whether process `pid` is gone: no such process, or a zombie nobody reaped yet.
fn gone(pid: i32) -> bool {
    let out = Command::new("ps").args(["-o", "stat=", "-p", &pid.to_string()]).output().expect("ps");
    let stat = String::from_utf8_lossy(&out.stdout);
    stat.trim().is_empty() || stat.trim().starts_with('Z')
}
