//! `simee mcp`'s logs (#4242): the real binary as a subprocess. With `--log-format json` stderr
//! is JSON lines and nothing else, and stdout stays the protocol.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Dir {
        let d = PathBuf::from("/tmp").join(format!("slog-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("home")).expect("dir");
        Dir(d)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `simee <server> <flags>`, its state and home in `dir`.
fn simee(dir: &Path, server: &str, flags: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_simee"));
    command
        .arg(server)
        .args(flags)
        .env("HOME", dir.join("home"))
        .env("SIMEE_STATE_DIR", dir.join("state"))
        .env("SIMEE_ANY_GUEST", "1")
        .env_remove("SIMEE_LEASE_OWNER")
        .env_remove("SIMEE_LOG_FORMAT")
        .env_remove("SIMEE_LOG_SINK")
        .env_remove("SIMEE_LOG_LEVEL")
        .env_remove("SIMEE_LOG_DIR");
    command
}

/// Every line of `log`, each a JSON object with the keys a line always has.
fn json_lines(log: &str) -> Vec<Value> {
    let parse = |line: &str| {
        let v: Value = serde_json::from_str(line).unwrap_or_else(|e| panic!("not JSON ({e}): {line}"));
        for key in ["time", "level", "target", "message"] {
            assert!(v[key].is_string(), "{key} in {line}");
        }
        v
    };
    log.lines().map(parse).collect()
}

/// The line of the failed `type`: refused for its `backend` before any device is looked for.
fn assert_failed_type(lines: &[Value]) {
    let failed: Vec<&Value> = lines.iter().filter(|v| v["message"] == "simee: call failed").collect();
    let [v] = failed[..] else { panic!("one failed call: {lines:?}") };
    assert_eq!((v["level"].as_str(), v["method"].as_str(), v["device"].as_str()), (Some("warn"), Some("type"), Some("Pixel 9")), "{v}");
    assert!(v["code"].is_string() && v["elapsed_ms"].is_u64(), "{v}");
    assert!(!format!("{lines:?}").contains("hunter2"), "what was typed is never logged: {lines:?}");
}

/// A short MCP session on stdio: initialize, list the tools, a call that fails, close stdin.
fn session(dir: &Path, flags: &[&str], env: &[(&str, &str)]) -> Output {
    let mut child = simee(dir, "mcp", flags)
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("simee mcp runs");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));
    let mut reply = String::new();
    for (id, request) in [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"type","arguments":{"device":"Pixel 9","text":"hunter2","backend":"bogus"}}}"#,
    ]
    .into_iter()
    .enumerate()
    {
        writeln!(stdin, "{request}").expect("write");
        stdin.flush().expect("flush");
        reply.clear();
        stdout.read_line(&mut reply).expect("reply");
        assert!(reply.contains(&format!("\"id\":{}", id + 1)), "{reply}");
    }
    drop(stdin);
    let mut rest = Vec::new();
    std::io::Read::read_to_end(&mut stdout, &mut rest).expect("stdout");
    let mut out = child.wait_with_output().expect("exit");
    out.stdout = rest;
    out
}

#[test]
fn json_format_writes_only_json_lines_on_stderr() {
    let d = Dir::new("json");
    let out = session(&d.0, &["--log-format", "json"], &[]);
    let stderr = String::from_utf8(out.stderr).expect("utf8");
    assert_failed_type(&json_lines(&stderr));
    assert!(stderr.contains("audit log"), "{stderr}");
}

#[test]
fn a_server_logs_its_calls_and_its_shutdown_as_json() {
    let d = Dir::new("serve");
    let socket = d.0.join("s.sock");
    let start = || {
        simee(&d.0, "serve", &["--socket", socket.to_str().expect("utf8"), "--log-format", "json", "--log-level", "debug"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("simee serve runs")
    };
    let mut server = start();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let stream = loop {
        match std::os::unix::net::UnixStream::connect(&socket) {
            Ok(s) => break s,
            Err(e) if std::time::Instant::now() > until || server.try_wait().expect("wait").is_some() => {
                let _ = server.kill();
                panic!("no server: {e}");
            }
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(20)),
        }
    };
    let mut replies = BufReader::new(stream.try_clone().expect("clone")).lines();
    let mut ask = |request: &str| {
        writeln!(&stream, "{request}").expect("write");
        replies.next().expect("a reply").expect("read")
    };
    assert!(ask(r#"{"id":1,"method":"help"}"#).contains("\"ok\":true"));
    let failed = ask(r#"{"id":2,"method":"type","params":{"device":"Pixel 9","text":"hunter2","backend":"bogus","owner":"session:s1"}}"#);
    assert!(failed.contains("\"ok\":false"), "{failed}");
    // A second server on the socket fails; its error is a line too.
    let second = start().wait_with_output().expect("exit");
    let lines = json_lines(&String::from_utf8(second.stderr).expect("utf8"));
    assert!(!second.status.success() && lines.iter().any(|v| v["level"] == "error"), "{lines:?}");
    let pid = server.id().to_string();
    assert!(Command::new("kill").args(["-INT", &pid]).status().expect("kill").success());
    let lines = json_lines(&String::from_utf8(server.wait_with_output().expect("exit").stderr).expect("utf8"));
    assert_failed_type(&lines);
    let has = |f: &dyn Fn(&Value) -> bool| assert!(lines.iter().any(f), "{lines:?}");
    has(&|v| v["message"] == "simee: call failed" && v["session"] == "s1");
    has(&|v| v["message"] == "simee: call started" && v["method"] == "type" && v["session"] == "s1" && v.get("elapsed_ms").is_none());
    has(&|v| v["message"] == "simee: heartbeat" && v["level"] == "info" && v["in_flight"].is_u64() && v["oldest_ms"].is_u64());
    has(&|v| v["message"] == "simee: call done" && v["method"] == "help" && v["level"] == "debug");
    has(&|v| v["message"].as_str().is_some_and(|m| m.contains("SIGINT")));
}

#[test]
fn text_is_the_default_and_the_environment_sets_the_format() {
    let d = Dir::new("text");
    let text = String::from_utf8(session(&d.0, &[], &[]).stderr).expect("utf8");
    assert!(text.starts_with("simee mcp: audit log ") && !text.contains("heartbeat"), "{text}");
    let json = String::from_utf8(session(&d.0, &[], &[("SIMEE_LOG_FORMAT", "json")]).stderr).expect("utf8");
    assert!(json.starts_with('{'), "{json}");
}

#[test]
fn the_file_sink_writes_json_to_the_log_directory_and_nothing_to_stderr() {
    let d = Dir::new("file");
    let logs = d.0.join("logs");
    let out = session(&d.0, &["--log-format", "json", "--log-sink", "file", "--log-dir", logs.to_str().expect("utf8")], &[]);
    assert!(out.stderr.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));
    let text = std::fs::read_to_string(logs.join("simee-mcp.log")).expect("the log file");
    assert!(text.lines().all(|l| serde_json::from_str::<Value>(l).is_ok()) && text.contains("audit log"), "{text}");
}

#[test]
fn a_level_that_hides_info_and_a_bad_setting() {
    let d = Dir::new("level");
    let quiet = session(&d.0, &["--log-level", "error"], &[]);
    assert!(quiet.stderr.is_empty(), "{}", String::from_utf8_lossy(&quiet.stderr));
    let bad = Command::new(env!("CARGO_BIN_EXE_simee"))
        .args(["mcp", "--log-sink", "syslog"])
        .env("HOME", d.0.join("home"))
        .output()
        .expect("runs");
    assert!(
        !bad.status.success() && String::from_utf8_lossy(&bad.stderr).contains("--log-sink"),
        "{}",
        String::from_utf8_lossy(&bad.stderr)
    );
}
