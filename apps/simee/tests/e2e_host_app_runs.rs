//! Apps that stay (`simee host-app --keep`, #5838) end to end: the same calls keep, drive and end simee's own Playground on host ART and
//! on an iOS runtime, from a `simee serve` of its own, and none of its processes outlives an unused run, a stop, or the server.
//!
//! ```text
//! SIMEE_E2E_HOST_APP=/path/to/playground-app-debug.apk SIMEE_E2E_HOST_APP_IOS=/path/to/Playground.app \
//!   cargo nextest run -p simee --test e2e_host_app_runs --run-ignored all
//! ```
#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::host_app_ios::WALKED;

/// A deadline for a hang, never a measure of speed.
const DEADLINE: Duration = Duration::from_secs(60);

struct Case {
    start: Value,
    /// Steps and what the screen says after each: the first call's, then the later one's, which needs the screen the first left.
    first: (&'static str, &'static str),
    then: (&'static str, &'static str),
}

fn cases() -> Vec<Case> {
    let mut all = Vec::new();
    match std::env::var("SIMEE_E2E_HOST_APP") {
        Ok(apk) => all.push(Case {
            start: json!({"apk": apk}),
            first: ("tap Skip", "Continue as Guest"),
            then: ("tap Continue as Guest", "Settings"),
        }),
        Err(_) => eprintln!("not run: Android, as SIMEE_E2E_HOST_APP isn't set"),
    }
    match std::env::var("SIMEE_E2E_HOST_APP_IOS") {
        Ok(app) => all.push(Case {
            start: json!({"app": app, "runtime": WALKED[0].0}),
            first: ("tap Settings", "Settings"),
            then: ("tap Demos", "SDK Status"),
        }),
        Err(_) => eprintln!("not run: iOS, as SIMEE_E2E_HOST_APP_IOS isn't set"),
    }
    all
}

/// `simee serve` with a folder of its own for what it runs. A short path: a socket's has to be.
struct Server {
    process: Child,
    dir: PathBuf,
}

impl Server {
    fn start(tag: &str) -> Server {
        let dir = PathBuf::from("/tmp").join(format!("sr-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("tmp")).expect("a folder");
        let process = Command::new(env!("CARGO_BIN_EXE_simee"))
            .args(["serve", "--socket"])
            .arg(dir.join("s"))
            .env("TMPDIR", dir.join("tmp"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .expect("simee runs");
        let server = Server { process, dir };
        until("the server answers", || server.call("form_factors", json!({})).is_ok());
        server
    }

    fn call(&self, method: &str, p: Value) -> Result<Value, String> {
        sim_api::call(&self.dir.join("s"), method, p).map_err(|e| e.to_string())
    }

    /// Starts `case`'s app to stay and gives its run's name.
    fn keep(&self, case: &Case, idle_s: u64) -> String {
        let mut p = case.start.clone();
        p["keep"] = json!(true);
        p["idle_s"] = json!(idle_s);
        p["steps"] = json!([case.first.0]);
        let v = self.call("host_app", p).expect("an answer");
        says(&v, case.first.1);
        assert_eq!((&v["running"], &v["sandboxed"]), (&json!(true), &json!(true)), "{v:#}");
        v["run"].as_str().expect("a name").to_owned()
    }

    fn act(&self, run: &str, steps: &[&str]) -> Result<Value, String> {
        self.call("host_app", json!({"run": run, "steps": steps}))
    }

    /// The processes of the one run there is: its first and all below it. (The server has others: after the first start it makes a boot image.)
    fn processes(&self) -> Vec<u32> {
        let table = Command::new("ps").args(["-axo", "pid=,ppid="]).output().expect("ps");
        let table: Vec<(u32, u32)> = String::from_utf8_lossy(&table.stdout)
            .lines()
            .filter_map(|l| {
                let mut of = l.split_whitespace().map(str::parse);
                Some((of.next()?.ok()?, of.next()?.ok()?))
            })
            .collect();
        let list = self.call("host_app_runs", json!({})).expect("a list");
        let mut found = vec![list["runs"][0]["pid"].as_u64().and_then(|p| u32::try_from(p).ok()).expect("a run")];
        let mut at = 0;
        while at < found.len() {
            let parent = found[at];
            found.extend(table.iter().filter(|(_, p)| *p == parent).map(|(pid, _)| *pid));
            at += 1;
        }
        found
    }

    /// The folders of runs that stay.
    fn folders(&self) -> Vec<PathBuf> {
        let all = std::fs::read_dir(self.dir.join("tmp")).expect("a folder").flatten().map(|e| e.path());
        all.filter(|p| p.join("run/results.jsonl").exists() || p.join("fed").exists()).collect()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn says(v: &Value, want: &str) {
    assert_eq!(v["status"], "done", "{v:#}");
    let texts = v["steps"].as_array().and_then(|s| s.last()).map(|s| s["texts"].to_string()).unwrap_or_default();
    assert!(texts.contains(want), "{want:?} isn't in {texts}");
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + DEADLINE;
    while !done() {
        assert!(Instant::now() < end, "not within {DEADLINE:?}: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn is_there(pid: u32) -> bool {
    Command::new("ps").args(["-p", &pid.to_string()]).stdout(Stdio::null()).status().expect("ps").success()
}

/// Which of `pids` are there, for a message.
fn still(pids: &[u32]) -> String {
    let named = pids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
    let out = Command::new("ps").args(["-o", "pid=,ppid=,stat=,command=", "-p", &named]).output().expect("ps");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn all_gone(pids: &[u32]) {
    assert!(!pids.is_empty(), "an app had processes");
    until("every process of the app has ended", || !pids.iter().any(|p| is_there(*p)));
}

#[test]
#[ignore = "needs what host_app needs and the Playground in SIMEE_E2E_HOST_APP, SIMEE_E2E_HOST_APP_IOS or both"]
fn an_app_is_kept_driven_and_ended_by_the_same_calls() {
    for case in cases() {
        let server = Server::start("drive");
        let run = server.keep(&case, 300);
        let pids = server.processes();
        let shot = server.dir.join("a.png");
        let v = server.act(&run, &[case.then.0, &format!("screenshot {}", shot.display()), "observe"]).expect("goes on");
        says(&v, case.then.1);
        assert!(std::fs::read(&shot).is_ok_and(|p| p.starts_with(b"\x89PNG") && p.len() > 10_000), "a drawn screen");
        assert!(v["steps"][2]["elements"].as_array().is_some_and(|e| !e.is_empty()), "{v:#}");
        let v = server.act(&run, &["tap No such thing"]).expect("an answer");
        assert_eq!((&v["status"], &v["running"]), (&json!("step_failed"), &json!(true)), "{v:#}");
        says(&server.act(&run, &["observe"]).expect("goes on"), case.then.1);
        let list = server.call("host_app_runs", json!({})).expect("a list");
        assert_eq!((&list["runs"][0]["run"], &list["runs"][0]["sandboxed"]), (&json!(run), &json!(true)), "{list:#}");
        server.call("host_app_stop", json!({"run": run})).expect("stops");
        assert_eq!(still(&pids), "", "a stop answers when its processes are gone");
        assert!(!pids.is_empty() && server.folders().is_empty(), "{:?}", server.folders());
        assert!(server.act(&run, &["observe"]).expect_err("ended").contains("host_app_stop"));
    }
}

#[test]
#[ignore = "needs what the other needs"]
fn an_unused_app_ends() {
    for case in cases() {
        let server = Server::start("idle");
        let run = server.keep(&case, 2);
        all_gone(&server.processes());
        until("the run's folder is gone", || server.folders().is_empty());
        assert!(server.act(&run, &["observe"]).expect_err("ended").contains("no call was about it"));
    }
}

/// Asked to stop, the server waits for its apps. Killed, they see it themselves.
#[test]
#[ignore = "needs what the other needs"]
fn no_app_outlives_its_server() {
    for case in cases() {
        for signal in ["-TERM", "-KILL"] {
            let mut server = Server::start("server");
            server.keep(&case, 300);
            let pids = server.processes();
            let sent = Command::new("kill").args([signal, &server.process.id().to_string()]).status().expect("kill");
            assert!(sent.success());
            until("the server ends", || server.process.try_wait().expect("wait").is_some());
            if signal == "-TERM" {
                assert_eq!(still(&pids), "", "gone before the server is");
                assert!(server.folders().is_empty(), "{:?}", server.folders());
            }
            all_gone(&pids);
        }
    }
}
