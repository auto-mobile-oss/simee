#![cfg(unix)]
//! The shaper's portable core (`native/netshape.c`), built with the host C compiler and run by
//! `native/netshape_test.c` against real host sockets: profile parsing and publishing, rule
//! matching and its cache, per-fd state, the I/O gates and pacing. Also checks that the shaper and
//! the Rust side (the proxy's `Profile::for_host`) give every host the same profile. Unix only: the C
//! test uses POSIX sockets and `-pthread`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use simee_netshape::{Profile, Rule};

/// This test's scratch directory. Cargo makes it when it builds the test, so one restored from a
/// cache without it (#4350) has none: made here.
fn tmp() -> &'static Path {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    dir
}

/// Builds `native/netshape_test.c` as `name` in this test's scratch directory.
fn build(name: &str) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("native/netshape_test.c");
    let out = tmp().join(name);
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    let built = Command::new(&cc).args(["-std=gnu11", "-O1", "-Wall", "-Wextra", "-pthread", "-o"]).arg(&out).arg(&src).output();
    let built = built.unwrap_or_else(|e| panic!("{cc}: {e}"));
    assert!(built.status.success(), "{cc} {}: {}", src.display(), String::from_utf8_lossy(&built.stderr));
    out
}

fn text(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

/// `-O1` compiles in 0.6 s against 1.0 s for `-O2` and the run (4 s, mostly pacing sleeps and waits for the profile to be noticed) is the same.
/// Both checks run the one binary, so a test run compiles the C program once (nextest gives each test
/// its own process, which would compile it once per test). Each check names itself on failure.
#[test]
fn shaper_core_passes_its_tests_and_agrees_with_the_proxy() {
    let bin = build("netshape_test");
    core_passes_its_tests(&bin);
    agrees_with_the_proxy_on_each_hosts_profile(&bin);
}

fn core_passes_its_tests(bin: &Path) {
    let out = Command::new(bin).env("TMPDIR", tmp()).output().expect("run netshape_test");
    assert!(out.status.success(), "shaper_core_passes_its_tests: {}", text(&out));
    // The C test skips its IPv6 cases where the host has no IPv6; say so in this test's output.
    for line in text(&out).lines().filter(|l| l.starts_with("SKIPPED:")) {
        println!("{line}");
    }
}

fn agrees_with_the_proxy_on_each_hosts_profile(bin: &Path) {
    let rule = |pattern: &str| Rule { pattern: pattern.into(), ..Rule::default() };
    let profile = Profile {
        latency_ms: 80,
        down_kbps: 1600,
        up_kbps: 400,
        loss_pct: 2,
        rules: vec![
            Rule { latency_ms: Some(5), offline: Some(false), ..rule("10.0.0.0/8") },
            Rule { offline: Some(true), ..rule("2001:db8::/32") },
            Rule { down_kbps: Some(64), up_kbps: Some(32), loss_pct: Some(30), ..rule("example.com") },
            Rule { latency_ms: Some(900), ..rule("192.168.1.5") },
            Rule { latency_ms: Some(1), ..rule("172.16.0.0/12") },
        ],
        ..Profile::default()
    };
    let conf = tmp().join("agree.conf");
    std::fs::write(&conf, profile.to_conf()).expect("write profile");
    let hosts = [
        "10.1.2.3",
        "11.0.0.1",
        "2001:db8::5",
        "2001:db9::5",
        "api.example.com",
        "EXAMPLE.com",
        "badexample.com",
        "192.168.1.5",
        "192.168.1.6",
        "172.31.0.1",
        "172.32.0.1",
        "other.test",
    ];
    let out = Command::new(bin).arg("effective").arg(&conf).args(hosts).output().expect("run netshape_test");
    assert!(out.status.success(), "shaper_and_proxy_agree_on_each_hosts_profile: {}", text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), hosts.len(), "shaper_and_proxy_agree_on_each_hosts_profile: {stdout}");
    for (line, host) in lines.iter().zip(hosts) {
        let p = profile.for_host(host);
        let bps = |kbps: u32| u64::from(kbps) * 1000 / 8;
        let want = format!("{host} {} {} {} {} {}", u8::from(p.offline), p.latency_ms, bps(p.down_kbps), bps(p.up_kbps), p.loss_pct);
        assert_eq!(*line, want, "shaper_and_proxy_agree_on_each_hosts_profile");
    }
}

/// simee posts the notification the shaper waits for its process to have registered for.
#[test]
fn the_network_change_notification_is_the_one_the_shaper_knows() {
    let src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("native/netshape.c")).expect("netshape.c is readable");
    assert!(src.contains(&format!("#define NWI_KEY \"{}\"", simee_netshape::NETWORK_CHANGED)));
}

/// A hook must not touch the thread-local `g_depth` before the constructor has run. Clang computes a
/// thread-local's address with a call to its thunk and hoists that to the function's entry, ahead of
/// any `g_ready` check, so iOS 26.5's distnoted aborted in `_tlv_bootstrap_error` from a hook that
/// libSystem's own initializer reached (#1239). Only the `noinline` `depth()` accessor may name it.
#[test]
fn the_thread_local_depth_is_reached_only_through_its_accessor() {
    let src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("native/netshape.c")).expect("netshape.c is readable");
    let code = src.lines().filter(|l| !l.trim_start().starts_with("//"));
    let uses: Vec<&str> = code.filter(|l| l.contains("g_depth")).collect();
    assert_eq!(uses.len(), 2, "g_depth: its declaration and depth()'s return, nothing else: {uses:?}");
    assert!(uses.iter().any(|l| l.contains("static __thread int g_depth")), "{uses:?}");
    assert!(uses.iter().any(|l| l.contains("return &g_depth;")), "{uses:?}");
    assert!(src.contains("__attribute__((noinline)) static int *depth(void)"));
}

/// `host_app`'s build of the shaper (`native/netshape_host.c`), which a run compiles with the host's C compiler as
/// `simee-emu-hostart` does, and whose Linux wrappers no run on a Mac reaches.
#[test]
fn the_shaper_for_host_app_builds() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("native/netshape_host.c");
    let out = tmp().join("netshape-host.so");
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    let mut command = Command::new(&cc);
    command
        .args(["-shared", "-fPIC", "-O1", "-Wall", "-Werror", "-Wno-unused-function", "-fvisibility=hidden", "-o"])
        .arg(&out)
        .arg(&src)
        .args(["-pthread", "-ldl"]);
    let built = command.output().unwrap_or_else(|e| panic!("{cc}: {e}"));
    assert!(built.status.success(), "{cc} {}: {}", src.display(), String::from_utf8_lossy(&built.stderr));
}
