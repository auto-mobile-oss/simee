//! The API's transport end to end (#246): the real `simee` binary serves, and `simee call`, a
//! client in this process and `simee mcp` use it, over a Unix socket or, on Windows, a named pipe.
//! The same test runs on both, so what one host answers the other does too, byte for byte.
//! Each subprocess has its own SDK, AVD home and `$HOME`, so no device is reached.

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// A deadline for a hang, never a measure of speed.
const DEADLINE: Duration = Duration::from_secs(60);

/// The endpoint `tag` serves on: a socket under a short directory in `/tmp` (the path must fit
/// `sockaddr_un`), or a pipe name; and the directory that holds the subprocess's state.
struct Endpoint {
    dir: PathBuf,
    path: PathBuf,
}

impl Endpoint {
    fn new(tag: &str) -> Endpoint {
        let name = format!("ss-{tag}-{}", std::process::id());
        let dir = if cfg!(unix) { PathBuf::from("/tmp").join(&name) } else { std::env::temp_dir().join(&name) };
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("home")).expect("dir");
        let path = if cfg!(unix) { dir.join("api.sock") } else { PathBuf::from(format!(r"\\.\pipe\simee-test-{name}")) };
        Endpoint { dir, path }
    }

    fn arg(&self) -> &str {
        self.path.to_str().expect("path")
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The subprocess, killed when the test ends.
struct Simee(Child);

impl Drop for Simee {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

impl Simee {
    /// Waits for the subprocess to exit on its own. A test that has asked it to stop (closed its
    /// stdin) waits here rather than reaching `Drop`: that kills a process still running, and one
    /// shutting down is still writing its coverage profile, which the kill truncates (#758).
    fn exit(&mut self) -> std::process::ExitStatus {
        let until = Instant::now() + DEADLINE;
        loop {
            if let Some(status) = self.0.try_wait().expect("wait") {
                return status;
            }
            assert!(Instant::now() < until, "simee didn't exit within {DEADLINE:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn command(at: &Endpoint, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_simee"));
    command
        .args(args)
        .env("HOME", at.dir.join("home"))
        .env("USERPROFILE", at.dir.join("home"))
        .env("ANDROID_HOME", at.dir.join("sdk"))
        .env("ANDROID_AVD_HOME", at.dir.join("avd"))
        .env_remove("ANDROID_SDK_ROOT")
        .env_remove("SIMEE_SOCKET")
        .stdin(Stdio::null());
    command
}

/// `simee serve` on `at`, once it answers.
fn serve(at: &Endpoint) -> Simee {
    let server =
        Simee(command(at, &["serve", "--socket", at.arg()]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("simee runs"));
    let until = Instant::now() + DEADLINE;
    while sim_api::call(&at.path, "identity", json!({})).is_err() {
        assert!(Instant::now() < until, "no server on {}", at.path.display());
        std::thread::sleep(Duration::from_millis(20));
    }
    server
}

#[test]
fn a_client_in_this_process_and_the_cli_get_the_same_replies() {
    let at = Endpoint::new("call");
    let _server = serve(&at);
    // A process of its own for the CLI: its stdout is the reply, as printed.
    let cli = |method: &str, params: &str| {
        let out = command(&at, &["call", method, params, "--socket", at.arg()]).stderr(Stdio::inherit()).output().expect("simee call");
        assert!(out.status.success(), "{method}: {}", out.status);
        String::from_utf8(out.stdout).expect("utf-8")
    };
    for (method, params) in [("identity", "{}"), ("form_factors", "{}"), ("form_factors", r#"{"platform":"android"}"#)] {
        let mine = sim_api::call(&at.path, method, serde_json::from_str(params).expect("params")).expect(method);
        let local =
            sim_api::call_method(&mut sim_api::Session::default(), method, &serde_json::from_str(params).expect("params")).expect(method);
        if method != "identity" {
            assert_eq!(mine, local, "{method}: the server answers as this process does");
        }
        assert_eq!(cli(method, params), format!("{}\n", serde_json::to_string_pretty(&mine).expect("json")), "{method}");
    }
    // One connection, several calls, an error in between: the connection goes on.
    let mut client = sim_api::Client::connect(&at.path).expect("connect");
    assert!(client.call("form_factors", &json!({})).is_ok());
    assert!(client.call("no_such_method", &json!({})).expect_err("unknown").contains("unknown method"));
    assert!(client.call("form_factors", &json!({})).is_ok());
    // The forwarding handshake: a command that must use the server (`SIMEE_REQUIRE_SERVER` fails
    // it otherwise) prints what the same command prints in its own process.
    drop(client);
    let via = |extra: &[(&str, &str)], args: &[&str]| {
        let mut run = command(&at, args);
        run.envs(extra.iter().copied());
        let out = run.stderr(Stdio::inherit()).output().expect("simee");
        assert!(out.status.success(), "{args:?}: {}", out.status);
        out.stdout
    };
    let forwarded = via(&[("SIMEE_SOCKET", at.arg()), ("SIMEE_REQUIRE_SERVER", "1")], &["form-factors"]);
    assert_eq!(forwarded, via(&[], &["--in-process", "form-factors"]));
}

#[test]
fn a_second_server_on_a_served_name_is_refused() {
    let at = Endpoint::new("twice");
    let _first = serve(&at);
    let second = command(&at, &["serve", "--socket", at.arg()]).stdout(Stdio::null()).stderr(Stdio::piped()).output().expect("simee serve");
    assert!(!second.status.success(), "a second `simee serve` ran on {}", at.path.display());
    assert!(sim_api::call(&at.path, "identity", json!({})).is_ok(), "the first server still answers");
}

#[test]
fn a_name_nobody_serves_is_a_plain_error_at_once() {
    let at = Endpoint::new("none");
    let start = Instant::now();
    let err = sim_api::call(&at.path, "identity", json!({})).expect_err("nothing listens");
    assert!(err.contains(at.arg()), "{err}");
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
}

/// MCP over stdio has no transport of its own to the API: the server runs the methods in its
/// process. It starts, and answers, on every host.
#[test]
fn mcp_over_stdio_answers_initialize_and_lists_tools() {
    let at = Endpoint::new("mcp");
    let mut server =
        Simee(command(&at, &["mcp"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().expect("simee mcp"));
    let mut stdin = server.0.stdin.take().expect("stdin");
    let mut stdout = BufReader::new(server.0.stdout.take().expect("stdout"));
    let mut ask = |request: Value| -> Value {
        writeln!(stdin, "{request}").expect("write");
        stdin.flush().expect("flush");
        let mut line = String::new();
        stdout.read_line(&mut line).expect("read");
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("`{line}`: {e}"))
    };
    let init = ask(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}}));
    assert_eq!(init["id"], 1, "{init}");
    let tools = ask(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}));
    let tools = tools["result"]["tools"].as_array().expect("tools");
    assert!(tools.iter().any(|t| t["name"] == "devices"), "{tools:?}");
    // Closing stdin is how a client ends the server: it exits by itself, not by a kill.
    drop(ask);
    drop(stdin);
    assert!(server.exit().success(), "simee mcp exits cleanly when its stdin closes");
}

/// Another user can't connect: the pipe's access list has one entry, an allow for the account that
/// runs the server, protected from inheritance, and none for Everyone, the administrators or the
/// system. Read back with `GetSecurityInfo` from the handle of a client connected to the live pipe,
/// so it is what the kernel checks against, not what the code meant to ask for.
#[cfg(windows)]
#[test]
fn the_pipe_is_open_to_its_owner_and_nobody_else() {
    use std::os::windows::io::AsHandle as _;

    let at = Endpoint::new("acl");
    let _server = serve(&at);
    let pipe = sim_winpipe::connect(at.arg(), Duration::from_secs(10)).expect("connect");
    let dacl = sim_winpipe::dacl(pipe.as_handle()).expect("the pipe's access list");
    let me = sim_winpipe::current_user_sid().expect("this account's SID");
    let entries = dacl.entries.expect("a list, not a null one that allows everyone");
    assert!(dacl.protected, "nothing is inherited into the list: {entries:?}");
    assert_eq!(entries.len(), 1, "one entry: {entries:?}");
    assert_eq!((entries[0].sid.as_str(), entries[0].allow, entries[0].inherited), (me.as_str(), true, false), "{entries:?}");
    assert_ne!(entries[0].mask, 0);
    let owner = sim_winpipe::owner_sid(pipe.as_handle()).expect("the pipe's owner");
    assert_eq!(owner, me, "the server names itself the owner, whatever its token's default owner is");
}
