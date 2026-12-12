//! `simee perf` against an empty performance store: its errors name CLI flags and commands, and
//! an empty listing says so. Unix only, like the other CLI tests: they share a socket-path helper.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Command, Output};

struct Env {
    root: PathBuf,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Env {
    fn new(tag: &str) -> Env {
        let root = PathBuf::from("/tmp").join(format!("cli-perf-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("root");
        Env { root }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_simee"))
            .args(args)
            .env("HOME", &self.root)
            .env("SIMEE_PERF_DIR", self.root.join("perf"))
            .env("SIMEE_SOCKET", self.root.join("s.sock"))
            .env_remove("ANDROID_HOME")
            .env_remove("ANDROID_SDK_ROOT")
            .output()
            .expect("run simee")
    }
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn check_without_rules_names_the_flags() {
    let env = Env::new("flags");
    let o = env.run(&["perf", "check", "lane-smoke-1"]);
    assert!(!o.status.success());
    let e = stderr(&o);
    assert!(e.contains("--budget") && e.contains("--baseline"), "{e}");
    assert!(!e.contains("`budget`"), "{e}");
}

#[test]
fn a_missing_baseline_names_the_commands() {
    let env = Env::new("cmds");
    let o = env.run(&["perf", "check", "lane-smoke-1", "--baseline", "nosuch"]);
    let e = stderr(&o);
    assert!(e.contains("simee perf baselines") && !e.contains("perf_baselines"), "{e}");
}

#[test]
fn a_baseline_of_an_empty_window_prints_clock_times() {
    let env = Env::new("times");
    let o = env.run(&["perf", "baseline", "lane-smoke-1", "b1", "--last", "15m"]);
    let e = stderr(&o);
    assert!(!o.status.success());
    assert!(e.contains(" UTC") && !e.contains("between 1"), "{e}");
    assert!(e.contains("simee perf metrics"), "{e}");
}

#[test]
fn empty_listings_say_so() {
    let env = Env::new("empty");
    assert!(stdout(&env.run(&["perf", "metrics"])).contains("no metrics recorded"));
    let o = env.run(&["perf", "baselines", "lane-smoke-1"]);
    assert!(stdout(&o).contains("no baselines for lane-smoke-1"), "{}", stdout(&o));
}
