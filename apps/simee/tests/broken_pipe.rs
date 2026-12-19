#![cfg(unix)]
//! A reader that closes the pipe early (`simee call help | head -1`) ends the command quietly
//! (#4423): no panic text, status 0 or 141 (128 + SIGPIPE), never 101.

use std::process::{Command, Stdio};

fn run_with_closed_stdout(args: &[&str]) -> (Option<i32>, String) {
    let dir = std::env::temp_dir().join(format!("simee-bp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let mut child = Command::new(env!("CARGO_BIN_EXE_simee"))
        .args(args)
        .env("HOME", &dir)
        .env("SIMEE_STATE_DIR", &dir)
        .env("SIMEE_AUTOSTART", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    // The reader goes away before the command has anything to print.
    drop(child.stdout.take());
    let out = child.wait_with_output().expect("wait");
    let _ = std::fs::remove_dir_all(&dir);
    (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn a_closed_stdout_ends_a_call_quietly() {
    let (code, stderr) = run_with_closed_stdout(&["--in-process", "call", "help", "{}"]);
    assert!(!stderr.contains("panicked") && !stderr.contains("Broken pipe"), "stderr: {stderr}");
    assert!(matches!(code, Some(0 | 141)), "status {code:?}, stderr: {stderr}");
}

/// Pin: a reader that keeps reading still gets the whole output and status 0.
#[test]
fn an_open_stdout_still_gets_the_output() {
    let out = Command::new(env!("CARGO_BIN_EXE_simee"))
        .args(["--in-process", "call", "help", "{}"])
        .env("SIMEE_AUTOSTART", "0")
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert!(!out.stdout.is_empty());
}
