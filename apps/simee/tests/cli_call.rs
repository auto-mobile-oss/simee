//! `simee call` on a deprecated method warns on stderr whether or not the call succeeds.
#![cfg(unix)]

use std::process::Command;

fn call(method: &str) -> (bool, String) {
    let dir = std::env::temp_dir().join(format!("cli-call-{method}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let out = Command::new(env!("CARGO_BIN_EXE_simee"))
        .args(["call", method, "{}", "--socket"])
        .arg(dir.join("none.sock"))
        .env("HOME", &dir)
        .output()
        .expect("run simee");
    let _ = std::fs::remove_dir_all(&dir);
    (out.status.success(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn a_failed_call_to_a_deprecated_method_still_warns() {
    let (ok, err) = call("defaults_read");
    assert!(!ok, "no server listens: {err}");
    assert!(err.contains("simee: warning:") && err.contains("prefs_read"), "warns: {err}");
}

#[test]
fn a_failed_call_to_a_current_method_does_not_warn() {
    let (ok, err) = call("prefs_read");
    assert!(!ok, "no server listens: {err}");
    assert!(!err.contains("simee: warning:"), "no warning: {err}");
}
