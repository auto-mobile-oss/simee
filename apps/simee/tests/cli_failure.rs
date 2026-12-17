#![cfg(unix)]
//! A result with `failure` (#4119) ends the command nonzero after printing it, and one without
//! ends it zero: the real binary against its own server, with `screenshot_compare` as the call
//! that needs no device.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const DEADLINE: Duration = Duration::from_secs(60);

/// A short directory under `/tmp` (the socket path must fit `sockaddr_un`), removed on drop.
struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn simee(dir: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_simee"));
    c.env("HOME", dir.join("home"))
        .env("ANDROID_HOME", dir.join("sdk"))
        .env("ANDROID_AVD_HOME", dir.join("avd"))
        .env_remove("ANDROID_SDK_ROOT")
        .env_remove("SIMEE_SOCKET")
        .stdin(Stdio::null());
    c
}

fn fixture(name: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/sim-api/tests/fixtures/compare").join(name).display().to_string()
}

#[test]
fn a_call_that_missed_its_goal_exits_nonzero_after_printing_its_result() {
    let dir = Dir(PathBuf::from("/tmp").join(format!("sf-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    std::fs::create_dir_all(dir.0.join("home")).expect("dir");
    let socket = dir.0.join("s.sock");
    let _server =
        Server(simee(&dir.0).args(["serve", "--socket"]).arg(&socket).stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("serve"));
    let start = Instant::now();
    while !socket.exists() {
        assert!(start.elapsed() < DEADLINE, "the server never listened");
        std::thread::sleep(Duration::from_millis(50));
    }
    let call = |a: &str, b: &str| {
        let params = format!(r#"{{"a": "{}", "b": "{}"}}"#, fixture(a), fixture(b));
        let out = simee(&dir.0).args(["call", "screenshot_compare", &params, "--socket"]).arg(&socket).output().expect("call");
        (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let (ok, out, err) = call("screen.png", "screen.png");
    assert!(ok && !out.contains("\"failure\""), "same screens pass: {out} {err}");
    let (ok, out, err) = call("screen.png", "moved_button.png");
    assert!(!ok, "different screens fail: {out}");
    assert!(out.contains("\"failure\"") && out.contains("\"changed_pct\""), "the result is still printed: {out}");
    assert!(err.contains("the images differ"), "the reason is the error: {err}");
}
