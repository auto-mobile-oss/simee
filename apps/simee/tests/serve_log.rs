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

/// A short MCP session on stdio: initialize, list the tools, close stdin.
fn session(dir: &Path, flags: &[&str], env: &[(&str, &str)]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_simee"))
        .arg("mcp")
        .args(flags)
        .env("HOME", dir.join("home"))
        .env("SIMEE_STATE_DIR", dir.join("state"))
        .env("SIMEE_ANY_GUEST", "1")
        .env_remove("SIMEE_LOG_FORMAT")
        .env_remove("SIMEE_LOG_SINK")
        .env_remove("SIMEE_LOG_LEVEL")
        .env_remove("SIMEE_LOG_DIR")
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
    let lines: Vec<&str> = stderr.lines().collect();
    assert!(!lines.is_empty(), "the audit log line, at least");
    for line in lines {
        let v: Value = serde_json::from_str(line).unwrap_or_else(|e| panic!("not JSON ({e}): {line}"));
        for key in ["time", "level", "target", "message"] {
            assert!(v[key].is_string(), "{key} in {line}");
        }
    }
    assert!(stderr.contains("audit log"), "{stderr}");
}

#[test]
fn text_is_the_default_and_the_environment_sets_the_format() {
    let d = Dir::new("text");
    let text = String::from_utf8(session(&d.0, &[], &[]).stderr).expect("utf8");
    assert!(text.starts_with("simee mcp: audit log "), "{text}");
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
    let quiet = session(&d.0, &["--log-level", "warn"], &[]);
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
