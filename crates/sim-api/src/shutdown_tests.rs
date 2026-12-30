//! `simee-api-core`'s shutdown, end to end: `simee serve`'s shutdown in a child process, on a
//! session of the real method table and a stream on fakes. The unit tests of its parts are
//! `simee-api-core`'s.

use std::io::{BufRead as _, BufReader, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use serde_json::json;
use sim_api_core::shutdown::*;

/// The environment variable that makes [`server_child`] serve instead of passing at once.
const CHILD: &str = "SIMEE_SHUTDOWN_CHILD";
/// How long a test waits for the child to get anywhere: a deadline for a hang, never a
/// measure of speed.
const DEADLINE: Duration = Duration::from_secs(60);

/// The child process's server (run only with [`CHILD`] set, by the tests below): `simee
/// serve`'s shutdown on a session whose host holds every boot (a `boot` waits for admission
/// until canceled), with one stream running on fakes that write their WHIP DELETE to
/// `<dir>/deletes` (or, `wedged`, never finish it). Says `ready` on stdout once it serves,
/// and `in-flight` once a call runs.
#[test]
fn server_child() {
    let Some(dir) = std::env::var_os(CHILD).map(PathBuf::from) else { return };
    let wedged = std::env::var_os("SIMEE_SHUTDOWN_WEDGED").is_some();
    drop(crate::methods::tests::held_android_session(&dir));
    let stream = sim_api_stream::testing::start_global_fake_stream(&dir.join("deletes"), wedged);
    assert_eq!(stream, "stream-1");
    let root = dir.clone();
    let make = move || crate::methods::tests::held_android_session(&root);
    std::thread::spawn(|| {
        let until = Instant::now() + DEADLINE;
        while in_flight() == 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        println!("in-flight");
    });
    let socket = dir.join("api.sock");
    let code = crate::serve_until_signal(&socket, std::sync::Arc::new(make), Duration::from_secs(30), || {
        println!("ready");
        Ok(())
    });
    std::process::exit(code.expect("serve"));
}

/// A short directory under `/tmp` (the socket path must fit `sockaddr_un`).
fn short_dir(tag: &str) -> sim_core::scratch::Scratch {
    let dir = sim_core::scratch::Scratch::short(&format!("sd-{tag}"));
    std::fs::create_dir_all(&dir).expect("dir");
    dir
}

struct Server {
    child: Child,
    lines: Receiver<String>,
    stderr: Option<ChildStderr>,
}

impl Server {
    fn start(dir: &Path, wedged: bool) -> Server {
        let mut cmd = Command::new(std::env::current_exe().expect("test binary"));
        cmd.args(["--exact", "shutdown_tests::server_child", "--nocapture", "--test-threads=1"])
            .env(CHILD, dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if wedged {
            cmd.env("SIMEE_SHUTDOWN_WEDGED", "1");
        }
        let mut child = cmd.spawn().expect("spawn the server child");
        let stdout = child.stdout.take().expect("stdout");
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        let stderr = child.stderr.take();
        Server { child, lines, stderr }
    }

    /// Waits for the child to print `want` on stdout (at the end of a line: the test harness
    /// starts the line with the test's name).
    fn expect_line(&self, want: &str) {
        let until = Instant::now() + DEADLINE;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) if line.trim_end().ends_with(want) => return,
                Ok(_) => {}
                Err(e) => panic!("no `{want}` from the child: {e}"),
            }
        }
    }

    fn signal(&self, sig: &str) {
        let ok = Command::new("kill").args([sig, &self.child.id().to_string()]).status().expect("kill").success();
        assert!(ok, "kill {sig}");
    }

    /// The child's exit status and its stderr, within the deadline (killed otherwise).
    fn exit(mut self) -> (ExitStatus, String) {
        let until = Instant::now() + DEADLINE;
        let status = loop {
            if let Some(status) = self.child.try_wait().expect("wait") {
                break status;
            }
            if Instant::now() > until {
                self.child.kill().ok();
                panic!("the child didn't exit within {DEADLINE:?}");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let mut err = String::new();
        if let Some(mut stderr) = self.stderr.take() {
            stderr.read_to_string(&mut err).ok();
        }
        (status, err)
    }
}

impl Drop for Server {
    /// A test that failed early leaves no server running.
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            self.child.kill().ok();
            self.child.wait().ok();
        }
    }
}

/// A call that waits for admission on the child's held host, sent on a connection of its
/// own; its reply comes back on the receiver.
fn boot_in_flight(socket: &Path) -> Receiver<Result<serde_json::Value, String>> {
    let mut client = crate::Client::connect(socket).expect("connect");
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(client.call("boot", &json!({"device": "pixel", "platform": "android", "admission": "wait"})));
    });
    rx
}

fn stopped_and_exited(sig: &str, code: i32) {
    let dir = short_dir(&sig[1..]);
    let socket = dir.join("api.sock");
    let server = Server::start(&dir, false);
    server.expect_line("ready");
    assert!(socket.exists(), "it serves on {}", socket.display());
    // The boot is the first call: the child says `in-flight` when any call is counted, and an
    // earlier call stays counted a moment after its reply arrives, so a call made first could
    // be what it saw, the signal could come before the boot was read, and the exit would
    // reset its connection with the request unread (#839).
    let reply = boot_in_flight(&socket);
    server.expect_line("in-flight");
    let streams = crate::call(&socket, "streams", json!({})).expect("streams");
    assert_eq!(streams.as_array().map(Vec::len), Some(1), "one stream runs: {streams}");
    server.signal(sig);
    let (status, err) = server.exit();
    assert_eq!(status.code(), Some(code), "{status}; stderr:\n{err}");
    let reply = reply.recv_timeout(DEADLINE).expect("a reply");
    let e = reply.expect_err("canceled");
    assert!(e.starts_with("canceled: server shutting down (admission: canceled after waiting"), "{e}");
    assert!(e.ends_with("nothing was booted)"), "{e}");
    assert!(!socket.exists(), "the socket is removed");
    let deletes = std::fs::read_to_string(dir.join("deletes")).unwrap_or_default();
    assert_eq!(deletes, "DELETE http://127.0.0.1:8889/sim/whip/session-0\n", "the stream was stopped with its DELETE");
    assert!(err.contains("shutting down"), "{err}");
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn sigint_cancels_calls_in_flight_stops_streams_removes_the_socket_and_exits_130() {
    stopped_and_exited("-INT", 130);
}

#[test]
fn sigterm_cancels_calls_in_flight_stops_streams_removes_the_socket_and_exits_143() {
    stopped_and_exited("-TERM", 143);
}

#[test]
fn the_first_signal_shuts_down_in_order_when_the_socket_file_is_gone() {
    let dir = short_dir("gone");
    let socket = dir.join("api.sock");
    let server = Server::start(&dir, false);
    server.expect_line("ready");
    // A tmp cleaner or an `rm`: nothing can connect to the server any more.
    std::fs::remove_file(&socket).expect("rm the socket");
    server.signal("-TERM");
    let (status, err) = server.exit();
    assert_eq!(status.code(), Some(143), "{status}; stderr:\n{err}");
    assert!(!err.contains("exiting now"), "one signal was enough: {err}");
    let deletes = std::fs::read_to_string(dir.join("deletes")).unwrap_or_default();
    assert_eq!(deletes, "DELETE http://127.0.0.1:8889/sim/whip/session-0\n", "the stream was stopped with its DELETE");
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn a_connection_made_during_the_shutdown_is_answered_canceled() {
    let dir = short_dir("late");
    let socket = dir.join("api.sock");
    // The stream's DELETE never finishes: the shutdown stays in progress until a second signal.
    let server = Server::start(&dir, true);
    server.expect_line("ready");
    server.signal("-INT");
    // Each call on a connection of its own: answered until the signal lands, then refused,
    // never dropped unanswered and never refused at connect.
    let until = Instant::now() + DEADLINE;
    let refused = loop {
        assert!(Instant::now() < until, "the server never said it was shutting down");
        match crate::call(&socket, "form_factors", json!({})) {
            Ok(_) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => break e,
        }
    };
    assert_eq!(refused, SHUTTING_DOWN);
    // The socket is still this server's while it shuts down: a new server finds it live and
    // can't take its path (and so can't lose its own socket to this one's cleanup).
    assert!(socket.exists(), "the socket stays until the shutdown removes it");
    let again = crate::call(&socket, "form_factors", json!({})).expect_err("refused");
    assert_eq!(again, SHUTTING_DOWN);
    server.signal("-TERM");
    let (status, err) = server.exit();
    assert_eq!(status.code(), Some(143), "{status}; stderr:\n{err}");
    assert!(!socket.exists(), "the socket is removed on a forced exit");
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn a_second_signal_exits_at_once_when_the_shutdown_is_stuck() {
    let dir = short_dir("twice");
    let socket = dir.join("api.sock");
    // The stream's DELETE never finishes: the first signal's shutdown never ends on its own.
    let server = Server::start(&dir, true);
    server.expect_line("ready");
    // Connected before the signal: the server stops accepting, not answering open connections.
    let mut client = crate::Client::connect(&socket).expect("connect");
    server.signal("-INT");
    // A call sent once the shutdown has begun isn't run.
    let until = Instant::now() + DEADLINE;
    let refused = loop {
        match client.call("form_factors", &json!({})) {
            Err(e) if e.starts_with(SHUTTING_DOWN) => break e,
            Err(e) => panic!("{e}"),
            Ok(_) if Instant::now() > until => panic!("the server never said it was shutting down"),
            Ok(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    assert_eq!(refused, SHUTTING_DOWN);
    server.signal("-TERM");
    let (status, err) = server.exit();
    assert_eq!(status.code(), Some(143), "{status}; stderr:\n{err}");
    assert!(err.contains("a second SIGTERM: exiting now"), "{err}");
    assert!(!socket.exists(), "the socket is removed on a forced exit too");
    assert!(!dir.join("deletes").exists(), "the stuck DELETE never finished");
    std::fs::remove_dir_all(dir).ok();
}
