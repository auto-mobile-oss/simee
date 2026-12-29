//! `SIMEE_NAMESPACE` and the shared-server guard (#4243), with the real binary: two namespaces
//! serve at once on private sockets, ports and device sets; an isolated client refuses the
//! default server. Each subprocess has its own `$TMPDIR` and `$HOME`, so no device is reached.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;
use sim_core::namespace::hash10;

const DEADLINE: Duration = Duration::from_secs(60);

struct Root(PathBuf);

impl Root {
    fn new(tag: &str) -> Root {
        let dir = PathBuf::from("/tmp").join(format!("ss-ns-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("home")).expect("dir");
        Root(dir)
    }

    fn simee(&self, args: &[&str]) -> Command {
        // Whole, as a test starts it in another directory: Bazel's path goes through /proc/self/cwd.
        let exe = std::fs::canonicalize(env!("CARGO_BIN_EXE_simee")).expect("simee");
        let mut c = Command::new(exe);
        c.args(args)
            .env("HOME", self.0.join("home"))
            .env("TMPDIR", &self.0)
            .env("XDG_STATE_HOME", self.0.join("state"))
            .env("ANDROID_HOME", self.0.join("sdk"))
            .env("ANDROID_AVD_HOME", self.0.join("avd"))
            .env_remove("ANDROID_SDK_ROOT")
            .env_remove("SIMEE_SOCKET")
            .env_remove("SIMEE_STATE_DIR")
            .env_remove("SIMEE_EMU_PORTS")
            .env_remove("SIMEE_IOS_DEVICE_SET")
            .env_remove("SIMEE_NAMESPACE")
            .env_remove("SIMEE_AUTOSTART")
            .stdin(Stdio::null());
        c
    }

    fn socket(&self, name: &str) -> PathBuf {
        self.0.join(format!("simee-{}.sock", hash10(name)))
    }
}

impl Drop for Root {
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

fn serve(root: &Root, name: &str) -> Server {
    let child = root.simee(&["serve"]).env("SIMEE_NAMESPACE", name).stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("simee");
    let server = Server(child);
    let until = Instant::now() + DEADLINE;
    while sim_api::call(&root.socket(name), "identity", json!({})).is_err() {
        assert!(Instant::now() < until, "no server for {name}");
        std::thread::sleep(Duration::from_millis(20));
    }
    server
}

/// What `doctor` prints for the namespace: its `key:` lines.
fn resolved(root: &Root, name: &str, extra: &[(&str, &str)]) -> String {
    let out =
        root.simee(&["--in-process", "doctor"]).env("SIMEE_NAMESPACE", name).envs(extra.iter().copied()).output().expect("simee doctor");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).expect("utf-8")
}

fn field<'a>(text: &'a str, key: &str) -> &'a str {
    text.lines().find_map(|l| l.strip_prefix(key)).unwrap_or_else(|| panic!("no {key} in {text}")).trim()
}

#[test]
fn two_namespaces_serve_at_once_without_sharing_anything() {
    let root = Root::new("two");
    let _a = serve(&root, "job-a");
    let _b = serve(&root, "job-b");
    assert_ne!(root.socket("job-a"), root.socket("job-b"));
    let (a, b) = (resolved(&root, "job-a", &[]), resolved(&root, "job-b", &[]));
    for key in ["socket:", "state dir:", "console ports:", "iOS device set:"] {
        assert_ne!(field(&a, key), field(&b, key), "{key}");
    }
    assert_eq!(field(&a, "socket:"), root.socket("job-a").to_str().unwrap());
}

#[test]
fn an_existing_variable_still_overrides_its_part() {
    let root = Root::new("over");
    let text = resolved(&root, "job-a", &[("SIMEE_EMU_PORTS", "7000-7015"), ("SIMEE_STATE_DIR", "/tmp/elsewhere")]);
    assert_eq!(field(&text, "console ports:"), "7000-7015");
    assert_eq!(field(&text, "state dir:"), "/tmp/elsewhere");
    assert_eq!(field(&text, "socket:"), root.socket("job-a").to_str().unwrap());
}

/// #6026: a new namespace's device set is out of Spotlight's index; one an older simee made is used
/// where it is, and when both have devices the one not used is named.
#[test]
fn an_older_simees_device_set_is_kept_and_a_second_one_is_named() {
    let root = Root::new("sets");
    let used = |extra: &[(&str, &str)]| field(&resolved(&root, "job-a", extra), "iOS device set:").to_owned();
    let new = used(&[]);
    assert!(new.ends_with("/namespaces/job-a/ios-set.noindex"), "{new}");
    let old = new.strip_suffix(".noindex").unwrap().to_owned();
    let device = |set: &str| {
        let dir = Path::new(set).join("409409A0-0000-4000-8000-000000000409");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("device.plist"), "").unwrap();
    };
    device(&old);
    assert_eq!(used(&[]), old);
    assert!(!Path::new(&new).exists(), "the old one isn't renamed");
    device(&new);
    let doctor = |extra: &[(&str, &str)]| {
        let out = root.simee(&["--in-process", "doctor"]).env("SIMEE_NAMESPACE", "job-a").envs(extra.iter().copied()).output().unwrap();
        (String::from_utf8(out.stdout).unwrap(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let (text, err) = doctor(&[]);
    assert_eq!(field(&text, "iOS device set:"), new);
    assert!(field(&text, "another set:").starts_with(&old), "{text}");
    assert!(err.contains("two iOS device sets") && err.contains(&format!("--set {old}")), "{err}");
    // The variable still wins, and then there is nothing to say.
    let (text, err) = doctor(&[("SIMEE_IOS_DEVICE_SET", &old)]);
    assert_eq!(field(&text, "iOS device set:"), old);
    assert!(!text.contains("another set:") && !err.contains("two iOS device sets"), "{err}");
}

/// #6025: a namespace nothing was created in has no simulators, and asking doesn't make its set. A
/// session in a set that was named and isn't there is refused, not made there.
#[cfg(target_os = "macos")]
#[test]
fn a_fresh_namespace_lists_no_simulators_and_makes_no_set() {
    let root = Root::new("fresh");
    let set = field(&resolved(&root, "job-a", &[]), "iOS device set:").to_owned();
    let run = |args: &[&str], set: &str| {
        let out = root.simee(args).env("SIMEE_NAMESPACE", "job-a").env("SIMEE_IOS_DEVICE_SET", set).output().unwrap();
        (out.status.success(), String::from_utf8(out.stdout).unwrap(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let (ok, out, err) = run(&["--in-process", "call", "devices", r#"{"platform": "ios"}"#], "");
    assert!(ok && serde_json::from_str::<serde_json::Value>(&out).unwrap() == json!([]), "{out}{err}");
    let (ok, out, err) = run(&["--in-process", "devices", "--platform", "ios"], "");
    assert!(ok && out.starts_with("no devices (") && out.contains(&set), "{out}{err}");
    let (ok, out, err) = run(&["--in-process", "call", "farm_status", "{}"], "");
    let farm: serde_json::Value = serde_json::from_str(&out).unwrap_or_default();
    let phones = farm["headroom"].as_array().into_iter().flatten().find(|h| h["platform"] == "ios" && h["form_factor"] == "phone");
    assert!(ok && phones.is_some_and(|h| h["booted"] == 0 && h["reusable"] == 0), "{out}{err}");
    let typo = root.0.join("typo");
    let open = r#"{"requirements": {"platform": "ios"}}"#;
    let (ok, _, err) = run(&["--in-process", "call", "session_open", open], typo.to_str().unwrap());
    assert!(!ok && err.contains("typo doesn't exist"), "{err}");
    assert!(!Path::new(&set).exists() && !typo.exists());
}

/// #5500: a script tells a host that isn't ready (this one has no SDK) from a check that didn't run.
#[test]
fn doctor_check_exits_1_when_not_ready_and_2_when_it_could_not_check() {
    let root = Root::new("doctor");
    let code = |c: &mut Command| c.output().expect("simee").status.code();
    assert_eq!(code(&mut root.simee(&["--in-process", "doctor"])), Some(0), "findings alone don't change the status");
    let out = root.simee(&["--in-process", "doctor", "--check", "--json"]).output().expect("simee");
    assert_eq!(out.status.code(), Some(1), "{}", String::from_utf8_lossy(&out.stderr));
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("the report is still printed");
    assert_eq!(report["summary"]["ready"], false);
    assert_eq!(code(root.simee(&["doctor", "--check"]).env("SIMEE_REQUIRE_SERVER", "1")), Some(2), "no server");
    assert_eq!(code(&mut root.simee(&["--namespace", "a/b", "doctor", "--check"])), Some(2), "refused before it started");
}

#[test]
fn a_bad_name_is_refused() {
    let root = Root::new("bad");
    let out = root.simee(&["--namespace", "a/b", "form-factors"]).output().expect("simee");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("SIMEE_NAMESPACE"), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn an_isolated_client_refuses_the_shared_server() {
    let root = Root::new("guard");
    let state = root.0.join("mine");
    // The shared socket, named outright: with `SIMEE_STATE_DIR` the default is the state dir's own (#4204).
    let shared = root.0.join("simee.sock");
    let refused = |c: &mut Command| {
        let out = c.output().expect("simee");
        assert!(!out.status.success());
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(err.contains("--allow-shared") && err.contains("SIMEE_STATE_DIR"), "{err}");
    };
    // It would start a server at the shared socket.
    refused(root.simee(&["form-factors"]).env("SIMEE_STATE_DIR", &state).env("SIMEE_SOCKET", &shared).env("SIMEE_AUTOSTART", "1"));
    refused(root.simee(&["serve"]).env("SIMEE_STATE_DIR", &state).env("SIMEE_SOCKET", &shared));
    assert!(!shared.exists(), "nothing was started");
    // With no server there and none to start, the command runs here as it always did.
    let out = root.simee(&["form-factors"]).env("SIMEE_STATE_DIR", &state).output().expect("simee");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    // The shared server asked for by name is reached.
    let _server = Server(
        root.simee(&["serve", "--allow-shared"])
            .env("SIMEE_STATE_DIR", &state)
            .env("SIMEE_SOCKET", &shared)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("simee"),
    );
    wait_for(&shared);
    refused(root.simee(&["form-factors"]).env("SIMEE_STATE_DIR", &state).env("SIMEE_SOCKET", &shared));
    let out = root
        .simee(&["--allow-shared", "form-factors"])
        .env("SIMEE_STATE_DIR", &state)
        .env("SIMEE_SOCKET", &shared)
        .output()
        .expect("simee");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

/// #4204: with `SIMEE_STATE_DIR` set the default socket is in it, so two state directories have
/// two servers and neither is the one at `$TMPDIR/simee.sock`.
#[test]
fn the_default_socket_is_in_the_state_directory() {
    let root = Root::new("statesock");
    let (a, b) = (root.0.join("state-a"), root.0.join("state-b"));
    let _server =
        Server(root.simee(&["serve"]).env("SIMEE_STATE_DIR", &a).stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("simee"));
    wait_for(&a.join("simee.sock"));
    assert!(!root.0.join("simee.sock").exists(), "not the shared socket");
    assert!(!b.join("simee.sock").exists(), "another state directory has its own");
}

/// #5499: `--state-dir` is `SIMEE_STATE_DIR` as a flag, for the server and its clients.
#[test]
fn a_server_and_a_client_given_the_same_state_dir_flag_meet_there() {
    let root = Root::new("stateflag");
    let (dir, other) = (root.0.join("mine"), root.0.join("other"));
    let flag = dir.to_str().unwrap();
    // The flag beats the variable.
    let _server = Server(
        root.simee(&["serve", "--state-dir", flag])
            .env("SIMEE_STATE_DIR", &other)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("simee"),
    );
    wait_for(&dir.join("simee.sock"));
    assert!(!other.join("simee.sock").exists());
    let out = root.simee(&["--state-dir", flag, "call", "identity"]).output().expect("simee");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let id: serde_json::Value = serde_json::from_slice(&out.stdout).expect("JSON");
    assert_eq!(id["state_dir"], flag);
    // A relative one is this directory's.
    let out = root.simee(&["--state-dir", "mine", "call", "identity"]).current_dir(&root.0).output().expect("simee");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn a_state_dir_flag_in_a_namespace_is_refused() {
    let root = Root::new("stateboth");
    let out = root.simee(&["--namespace", "job-a", "--state-dir", "/tmp/x", "form-factors"]).output().expect("simee");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("both name a state directory"), "{}", String::from_utf8_lossy(&out.stderr));
}

fn wait_for(path: &Path) {
    let until = Instant::now() + DEADLINE;
    while sim_api::call(path, "identity", json!({})).is_err() {
        assert!(Instant::now() < until, "no server on {}", path.display());
        std::thread::sleep(Duration::from_millis(20));
    }
}
