//! Software mode's QEMU dies with `emu` however `emu` ends (#967): `emu __die-with-parent`.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Whether process `pid` is gone (or only a zombie waiting for a reaper).
fn gone(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat.rsplit_once(") ").is_some_and(|(_, rest)| rest.starts_with('Z')),
    }
}

/// A shell stands in for `emu`'s launcher and QEMU is a `sleep`. The shell waits until the
/// helper has exec'd `sleep` (so the death signal is armed, and the helper's "parent already
/// gone" exit can't be what ends it), then exits: the guarded `sleep` must die. An unguarded one
/// survives, which shows the test would notice.
#[test]
fn the_guarded_child_dies_when_its_parent_does() {
    let emu = env!("CARGO_BIN_EXE_emu");
    let run = |guarded: bool| -> u32 {
        let start = if guarded { format!("{emu} __die-with-parent $$ -- sleep 300") } else { "sleep 300".to_string() };
        let script = format!(
            "{start} >/dev/null 2>&1 & pid=$!; n=0; \
             while [ \"$(cat /proc/$pid/comm 2>/dev/null)\" != sleep ] && [ $n -lt 500 ]; do n=$((n+1)); sleep 0.02; done; \
             [ \"$(cat /proc/$pid/comm 2>/dev/null)\" = sleep ] && echo $pid"
        );
        let out = Command::new("/bin/sh").args(["-c", &script]).stdout(Stdio::piped()).output().expect("sh");
        String::from_utf8_lossy(&out.stdout).trim().parse().expect("the child never exec'd `sleep` within 10 s")
    };
    let kept = run(false);
    let guarded = run(true);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !gone(guarded) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let (guarded_gone, kept_gone) = (gone(guarded), gone(kept));
    // Tidy up the control before asserting; its pid is this test's own sleep.
    let _ = Command::new("kill").arg(kept.to_string()).status();
    assert!(guarded_gone, "the guarded child outlived its parent");
    assert!(!kept_gone, "the control child died too: the test shows nothing");
}

#[test]
fn a_parent_that_is_already_gone_is_an_error_not_an_orphan() {
    let emu = env!("CARGO_BIN_EXE_emu");
    let out = Command::new(emu).args(["__die-with-parent", "1999999", "--", "sleep", "300"]).output().expect("emu");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("already gone"), "{}", String::from_utf8_lossy(&out.stderr));
}

/// The wrapper isn't the emulator: with `SIMEE_FRAME_TRACE` set it must not start a trace writer
/// (a header-only file that the analysis glob would pick up). This catches only a wrapper that
/// stays alive instead of calling `exec`: the wrapper `exec`s at once and a writer sleeps a period
/// before its first write, so a writer started too early never writes here. The order of the
/// wrapper dispatch and the trace start is pinned by `early_steps`' unit tests in `main.rs`.
#[test]
fn the_wrapper_writes_no_frame_trace() {
    let emu = env!("CARGO_BIN_EXE_emu");
    let dir = std::env::temp_dir().join(format!("emu-wrapper-trace-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let script = format!("{emu} __die-with-parent $$ -- sleep 0.5 >/dev/null 2>&1");
    let status = Command::new("/bin/sh")
        .args(["-c", &script])
        .env("SIMEE_FRAME_TRACE", dir.join("ft"))
        .env("SIMEE_FRAME_TRACE_PERIOD_MS", "50")
        .status()
        .expect("sh");
    assert!(status.success());
    let files: Vec<_> = std::fs::read_dir(&dir).expect("read").flatten().map(|e| e.file_name()).collect();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(files.is_empty(), "the wrapper left trace files: {files:?}");
}
