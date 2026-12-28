//! A socket file nobody listens on, as a crashed server leaves, for the tests that expect a refusal.
//!
//! The listener is bound and dropped in a child process, never here: a test thread that forks
//! meanwhile hands its child a copy of any listener this process holds, and the socket accepts
//! until that child execs, so a connect that must be refused succeeds.

use std::path::Path;

const PATH: &str = "SIMEE_STALE_SOCKET_PATH";

/// Leaves a socket file at `path` with no listener, and none in this process.
pub(crate) fn leave(path: &Path) {
    let exe = std::env::current_exe().expect("exe");
    let status = std::process::Command::new(exe)
        .args(["--exact", "stale_socket::binds_and_exits", "--test-threads=1"])
        .env(PATH, path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("spawn");
    assert!(status.success(), "the child that binds the socket failed: {status}");
    assert!(path.exists(), "the child left no socket at {}", path.display());
}

/// The child of [`leave`]: binds the socket and exits, which closes the listener and keeps the file.
#[test]
fn binds_and_exits() {
    let Some(path) = std::env::var_os(PATH) else { return };
    drop(std::os::unix::net::UnixListener::bind(path).expect("bind"));
}
