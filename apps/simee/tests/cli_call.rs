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

/// #5119: only the one-shot CLI may ask for a longer idle window, up to 60 minutes, and every way it
/// opens a session says that it is one. Each of these is refused before a device is looked for.
#[test]
fn session_open_is_a_one_shot_client_with_a_window_of_at_most_an_hour() {
    let dir = std::env::temp_dir().join(format!("cli-session-open-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_simee"))
            .args(args)
            .arg("--in-process")
            .env("HOME", &dir)
            .env("SIMEE_STATE_DIR", &dir)
            .output()
            .expect("run simee");
        assert!(!out.status.success(), "{args:?}");
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let android = r#"{"platform":"android"}"#;
    let by_command = run(&["session-open", android, "--idle-s", "3601"]);
    let by_call = run(&["call", "session_open", r#"{"requirements":{"platform":"android"},"idle_s":3601}"#]);
    let ttl = run(&["call", "session_open", r#"{"requirements":{"platform":"android"},"ttl_s":600}"#]);
    let positional = run(&["session-open", android, "600"]);
    let _ = std::fs::remove_dir_all(&dir);
    for err in [by_command, by_call] {
        assert!(err.contains("idle_s must be 120-3600"), "{err}");
    }
    assert!(ttl.contains("a session has no `ttl_s`"), "{ttl}");
    assert!(positional.contains("unexpected argument '600'"), "{positional}");
}
