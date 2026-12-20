//! `simee call` warns on stderr only for a deprecated method (none is now; the warning line is unit-tested in `main.rs`).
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
fn a_failed_call_to_defaults_read_does_not_warn() {
    let (ok, err) = call("defaults_read");
    assert!(!ok, "no server listens: {err}");
    assert!(!err.contains("simee: warning:"), "stays, no warning (#4641): {err}");
}

#[test]
fn a_failed_call_to_a_current_method_does_not_warn() {
    let (ok, err) = call("prefs_read");
    assert!(!ok, "no server listens: {err}");
    assert!(!err.contains("simee: warning:"), "no warning: {err}");
}

/// #4204: `--in-process` runs the method here, with no server; an unknown parameter is refused
/// with the nearest one, in process and nothing else.
#[test]
fn call_in_process_needs_no_server_and_refuses_an_unknown_parameter() {
    let dir = std::env::temp_dir().join(format!("cli-call-inproc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let run = |params: &str| {
        Command::new(env!("CARGO_BIN_EXE_simee"))
            .args(["call", "help", params, "--in-process", "--socket"])
            .arg(dir.join("none.sock"))
            .env("HOME", &dir)
            .env("SIMEE_STATE_DIR", &dir)
            .output()
            .expect("run simee")
    };
    let ok = run("{}");
    assert!(ok.status.success(), "{}", String::from_utf8_lossy(&ok.stderr));
    let refused = run(r#"{"method":"x"}"#);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!refused.status.success());
    let err = String::from_utf8_lossy(&refused.stderr);
    assert!(err.contains("`help` has no parameter `method`"), "{err}");
}
