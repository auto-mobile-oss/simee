#![cfg(unix)]
//! `simee serve` and `simee mcp` on SIGINT and SIGTERM (#388): the real binary as a subprocess,
//! with its own SDK, AVD home and `$HOME`, so no device is reached. It shuts down in order,
//! removes its socket and exits with 128 + the signal. (`sim-api`'s `shutdown` tests cover the
//! in-flight calls, the streams and a second signal.) SIGHUP reads `--config`'s file again (#4280).

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// A deadline for a hang, never a measure of speed.
const DEADLINE: Duration = Duration::from_secs(60);

/// A short directory under `/tmp` (the socket path must fit `sockaddr_un`), removed on drop.
struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Dir {
        let dir = PathBuf::from("/tmp").join(format!("ss-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("home")).expect("dir");
        Dir(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The subprocess, killed if a test fails before it exits.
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
    fn command(dir: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_simee"));
        command
            .args(args)
            .env("HOME", dir.join("home"))
            .env("ANDROID_HOME", dir.join("sdk"))
            .env("ANDROID_AVD_HOME", dir.join("avd"))
            .env_remove("ANDROID_SDK_ROOT")
            .env_remove("SIMEE_SOCKET")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    fn start(dir: &Path, args: &[&str]) -> Simee {
        Simee(Simee::command(dir, args).spawn().expect("simee runs"))
    }

    /// With its stdin and stdout piped (an MCP client's end).
    fn start_piped(dir: &Path, args: &[&str]) -> Simee {
        Simee(Simee::command(dir, args).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().expect("simee runs"))
    }

    fn signal(&self, sig: &str) {
        let ok = Command::new("kill").args([sig, &self.0.id().to_string()]).status().expect("kill").success();
        assert!(ok, "kill {sig}");
    }

    fn exit(mut self) -> ExitStatus {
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

/// Waits until a server answers on `socket`.
fn wait_for_server(socket: &Path) {
    let until = Instant::now() + DEADLINE;
    while sim_api::call(socket, "form_factors", serde_json::json!({})).is_err() {
        assert!(Instant::now() < until, "no server on {}", socket.display());
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn serve_stops_on(sig: &str, code: i32) {
    let dir = Dir::new(&sig[1..]);
    let socket = dir.0.join("api.sock");
    let simee = Simee::start(&dir.0, &["serve", "--socket", socket.to_str().expect("path")]);
    wait_for_server(&socket);
    simee.signal(sig);
    let status = simee.exit();
    assert_eq!(status.code(), Some(code), "{status}");
    assert!(!socket.exists(), "the socket is removed");
}

/// #5463: the record a supervisor finds the server by.
#[test]
fn serve_writes_a_pid_file_refuses_a_live_one_and_removes_its_own() {
    let dir = Dir::new("pidfile");
    let (socket, pid_file) = (dir.0.join("api.sock"), dir.0.join("serve.pid"));
    // Stale: no process has this PID (over every host's limit).
    std::fs::write(&pid_file, r#"{"pid": 2000000000}"#).expect("stale");
    let args = ["serve", "--socket", socket.to_str().expect("path"), "--pid-file", pid_file.to_str().expect("path")];
    let simee = Simee::start(&dir.0, &args);
    wait_for_server(&socket);
    let read = || std::fs::read_to_string(&pid_file).expect("the PID file");
    let record: serde_json::Value = serde_json::from_str(&read()).expect("JSON");
    let id = sim_api::call(&socket, "identity", serde_json::json!({})).expect("identity");
    assert_eq!(record["pid"], simee.0.id());
    assert_eq!(record["socket"], socket.to_str().expect("path"));
    for key in ["version", "build", "state_dir"] {
        assert_eq!(record[key], id[key], "{key}");
    }
    // Another server over a live record: refused, its socket gone, the record untouched.
    let second = dir.0.join("second.sock");
    let refused = Simee::command(&dir.0, &["serve", "--socket", second.to_str().expect("path"), "--pid-file", args[4]])
        .stderr(Stdio::piped())
        .output()
        .expect("simee runs");
    assert!(!refused.status.success());
    let said = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert!(said.contains(&format!("names process {}", simee.0.id())), "{said}");
    assert!(!second.exists());
    assert_eq!(serde_json::from_str::<serde_json::Value>(&read()).expect("JSON"), record);
    simee.signal("-TERM");
    assert_eq!(simee.exit().code(), Some(143));
    assert!(!pid_file.exists() && !socket.exists());
}

#[test]
fn serve_drains_once_its_launcher_is_gone_and_no_connection_is_open() {
    let dir = Dir::new("orphan");
    let (socket, pid_file) = (dir.0.join("api.sock"), dir.0.join("serve.pid"));
    let mut launcher = Command::new("sleep").arg("600").spawn().expect("sleep");
    let pid = launcher.id().to_string();
    let (socket_arg, file_arg) = (socket.to_str().expect("path"), pid_file.to_str().expect("path"));
    let args = ["serve", "--socket", socket_arg, "--pid-file", file_arg, "--launcher-pid", &pid, "--orphan-idle", "1"];
    let simee = Simee::start(&dir.0, &args);
    wait_for_server(&socket);
    launcher.kill().expect("kill");
    launcher.wait().expect("reaped");
    assert_eq!(simee.exit().code(), Some(143), "as SIGTERM");
    assert!(!pid_file.exists() && !socket.exists());
}

#[test]
fn serve_on_sigint_removes_its_socket_and_exits_130() {
    serve_stops_on("-INT", 130);
}

#[test]
fn serve_on_sigterm_removes_its_socket_and_exits_143() {
    serve_stops_on("-TERM", 143);
}

#[test]
fn mcp_on_sigterm_exits_143_with_its_stdin_still_open() {
    use std::io::{BufRead as _, Write as _};
    let dir = Dir::new("mcp");
    let mut simee = Simee::start_piped(&dir.0, &["mcp"]);
    let mut stdin = simee.0.stdin.take().expect("stdin");
    let mut stdout = std::io::BufReader::new(simee.0.stdout.take().expect("stdout"));
    // Answered: the server is up, so its signals are watched.
    let init = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}});
    writeln!(stdin, "{init}").expect("write");
    stdin.flush().expect("flush");
    let mut line = String::new();
    stdout.read_line(&mut line).expect("read");
    assert!(line.contains("\"id\":1"), "{line}");
    simee.signal("-TERM");
    let status = simee.exit();
    assert_eq!(status.code(), Some(143), "{status}");
    drop(stdin);
}

#[test]
fn a_config_sets_the_server_up_and_sighup_applies_it_again() {
    let dir = Dir::new("hup");
    let (config, state, socket) = (dir.0.join("host.toml"), dir.0.join("state"), dir.0.join("api.sock"));
    let write = |rest: &str| {
        let text = format!("state_dir = \"{}\"\nsocket = \"{}\"\n{rest}", state.display(), socket.display());
        std::fs::write(&config, text).expect("config");
    };
    write("goldens = [\"nope\"]\n[ceilings]\ntotal = 3\n[[pools]]\nname = \"ci\"\nplatform = \"android\"\nwarm_min = 1\nmax = 1\n");
    // No socket, state directory or anything else from the environment: the file alone.
    let mut command = Simee::command(&dir.0, &["serve", "--config", config.to_str().expect("path")]);
    for var in ["SIMEE_STATE_DIR", "SIMEE_NAMESPACE", "SIMEE_EMU_PORTS", "SIMEE_LOG_LEVEL", "SIMEE_MCP_TOOLSETS"] {
        command.env_remove(var);
    }
    let simee = Simee(command.spawn().expect("simee runs"));
    wait_for_server(&socket);
    let call = |method: &str| sim_api::call(&socket, method, serde_json::json!({})).expect(method);
    assert_eq!(call("farm_ceiling")["ceiling"], 3);
    let pool = state.join("broker/pools/ci.json");
    assert!(pool.exists(), "the pool is declared before the server answers");
    let ready = call("ready");
    let reasons = ready["reasons"].to_string();
    assert_eq!(ready["ready"], false);
    assert!(reasons.contains("golden `nope`") && reasons.contains("pool `ci`: 0 of 1 members warm"), "{ready}");

    write("[ceilings]\ntotal = 5\n");
    simee.signal("-HUP");
    // The pool goes too: at once, or at the next try when a pool pass held it.
    let until = Instant::now() + DEADLINE;
    while call("farm_ceiling")["ceiling"] != 5 || pool.exists() {
        assert!(Instant::now() < until, "SIGHUP didn't apply the file");
        std::thread::sleep(Duration::from_millis(50));
    }
    simee.signal("-TERM");
    assert_eq!(simee.exit().code(), Some(143));
}
