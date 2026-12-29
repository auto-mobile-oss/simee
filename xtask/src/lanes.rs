//! How `cargo xtask check` spends a 4-CPU machine: the cargo steps run one after another (they share
//! `target/` and its lock), the light steps (linters, the scripts' stub tests, the Python scope
//! checks) run beside them on a few threads, and a step that CI's own scope says the change can't
//! reach is skipped.
//!
//! The scheduler is generic over how a step runs, so tests drive it with sleeping stand-ins and
//! count how many ran at once.

use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::{Planned, Step};

/// Which of CI's jobs a step stands for: the step is skipped when `scripts/ci-scope.py changes`
/// says the change can't reach that job (CI skips the job too).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    /// ci.yml's `linux` job: clippy, rustdoc and the tests of the whole workspace.
    Linux,
    /// ci.yml's `lint` scope: what the macOS cross-lint (`mac-cross-lint`) and a Mac's own lint run for.
    Lint,
}

/// The scopes that gate steps and the crates whose tests a change reaches, from
/// `scripts/ci-scope.py changes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub linux: bool,
    pub lint: bool,
    /// The `tests=` crates (the changed ones and every crate that depends on them), or `None` for
    /// the whole workspace: `all`, an empty list (a Linux-only crate's reach is invisible to
    /// `cargo metadata` on another host, so the empty list isn't "no tests"), or a line that
    /// doesn't parse.
    pub tests: Option<Vec<String>>,
    /// The same for a Linux host (`tests_linux=`): `tests` follows a change only when it reaches
    /// `lint`, so a Linux-only crate beside another crate's change is `all` here.
    pub tests_linux: Option<Vec<String>>,
}

impl Scope {
    /// What a change nobody could scope reaches: everything.
    pub const EVERYTHING: Scope = Scope { linux: true, lint: true, tests: None, tests_linux: None };

    /// Reads `ci-scope.py changes`' `key=value` lines. `None` when either key is missing or isn't
    /// `true`/`false`: the caller then runs everything.
    pub fn parse(output: &str) -> Option<Scope> {
        let value = |key: &str| {
            output.lines().find_map(|l| l.strip_prefix(key).and_then(|r| r.strip_prefix('='))).and_then(|v| match v.trim() {
                "true" => Some(true),
                "false" => Some(false),
                _ => None,
            })
        };
        Some(Scope {
            linux: value("linux")?,
            lint: value("lint")?,
            tests: Scope::parse_tests(output, "tests"),
            tests_linux: Scope::parse_tests(output, "tests_linux"),
        })
    }

    /// The `tests=` (or `tests_linux=`) line as a crate list; `None` (the whole workspace) unless it names crates.
    fn parse_tests(output: &str, key: &str) -> Option<Vec<String>> {
        let list = output.lines().find_map(|l| l.strip_prefix(key).and_then(|r| r.strip_prefix('=')))?;
        let crates: Vec<String> = list.split_whitespace().map(str::to_owned).collect();
        let name = |c: &String| c.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_');
        (!crates.is_empty() && crates.iter().all(|c| name(c) && c != "all")).then_some(crates)
    }

    /// Asks `scripts/ci-scope.py changes` what `changed` (since `base`) reaches. Everything when it
    /// can't say: no `base`, no python, a script that fails.
    pub fn probe(root: &Path, base: Option<&str>, changed: &[String]) -> Scope {
        match base {
            Some(rev) => Scope::probe_against(root, &["--base", rev], changed),
            None => Scope::EVERYTHING,
        }
    }

    /// [`Scope::probe`] with `ci-scope.py`'s own arguments for the other side of the change
    /// (`--base <rev>`, or `--base-tree <dir>`).
    pub fn probe_against(root: &Path, against: &[&str], changed: &[String]) -> Scope {
        let spawned = Command::new("python3")
            .args(["scripts/ci-scope.py", "changes"])
            .args(against)
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = spawned else { return Scope::EVERYTHING };
        if let Some(mut stdin) = child.stdin.take() {
            use std::io::Write as _;
            // The paths are written from a thread: a long list must not fill the pipe while the
            // child fills its own.
            let paths = changed.join("\n");
            std::thread::spawn(move || {
                let _ = stdin.write_all(paths.as_bytes());
            });
        }
        match child.wait_with_output() {
            Ok(out) if out.status.success() => Scope::parse(&String::from_utf8_lossy(&out.stdout)).unwrap_or(Scope::EVERYTHING),
            _ => Scope::EVERYTHING,
        }
    }

    /// Why `gate` is closed for this scope, or `None` when its step runs.
    pub fn closed(&self, gate: Gate) -> Option<String> {
        let (open, job) = match gate {
            Gate::Linux => (self.linux, "linux"),
            Gate::Lint => (self.lint, "lint"),
        };
        (!open).then(|| format!("ci-scope: nothing the change touches reaches CI's {job} scope (CI skips it too)"))
    }
}

/// Set to run the whole workspace's tests whatever the change reaches (as `--all` does).
pub const ALL_TESTS_VAR: &str = "SIMEE_CHECK_ALL_TESTS";

/// The tests step's arguments narrowed to `crates`: `--workspace` (and the `--exclude xtask` that
/// follows it on Windows) becomes `-p <crate>` for each, xtask left out where it was excluded.
/// `None` when the arguments have no `--workspace` to replace.
pub fn narrow_tests(args: &[String], crates: &[String]) -> Option<Vec<String>> {
    let at = args.iter().position(|a| a == "--workspace")?;
    let mut rest = args.to_vec();
    let excluded_xtask = rest.get(at + 1).is_some_and(|a| a == "--exclude") && rest.get(at + 2).is_some_and(|a| a == "xtask");
    let mut narrowed: Vec<String> = Vec::new();
    for c in crates.iter().filter(|c| !(excluded_xtask && *c == "xtask")) {
        narrowed.extend(["-p".to_owned(), c.clone()]);
    }
    if narrowed.is_empty() {
        return None;
    }
    rest.splice(at..at + if excluded_xtask { 3 } else { 1 }, narrowed);
    Some(rest)
}

/// Which thread runs a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    /// Builds in `target/`: one at a time, in plan order.
    Cargo,
    /// Linters and scripts: a few at once, beside the cargo lane.
    Light,
}

pub fn lane(step: &Step) -> Lane {
    if step.program == "cargo" || step.args.iter().any(|a| a == "cargo" || a.contains("cargo ")) { Lane::Cargo } else { Lane::Light }
}

/// The cores of the `waaagh build run` grant this runs in, on a machine several builds share.
pub const GRANTED_CORES_VAR: &str = "WAAAGH_BUILD_CORES";

/// The cores to use: the grant's (`granted`, [`GRANTED_CORES_VAR`]), else the host's `cpus`. Anything but a
/// positive whole number is no grant, as in `scripts/cores.sh`.
pub fn cores(granted: Option<&str>, cpus: usize) -> usize {
    granted.and_then(|g| g.parse().ok()).filter(|&n| n > 0).unwrap_or(cpus)
}

/// How many light steps run at once: half the CPUs, as the cargo lane builds on the rest.
pub fn light_workers(cpus: usize) -> usize {
    (cpus / 2).max(1)
}

/// What became of one planned step.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome<T> {
    /// A skip line or a note: nothing ran.
    NotRun,
    /// Its gate was closed: nothing ran, and this is why.
    GateClosed(String),
    Ran(T),
}

/// Runs the planned steps: the cargo ones in order on this thread, the light ones on `workers`
/// threads at the same time. `gate` says why a step's gate is closed (the first cargo step with a
/// gate may wait on it: the scope is being computed). Returns one outcome per planned step, in plan order.
pub fn schedule<T: Send>(
    steps: &[Planned],
    workers: usize,
    run: &(impl Fn(&Step) -> T + Sync),
    gate: &(impl Fn(Gate) -> Option<String> + Sync),
    begin: impl FnOnce() + Send,
) -> Vec<Outcome<T>> {
    let results: Mutex<HashMap<usize, Outcome<T>>> = Mutex::new(HashMap::new());
    let light: Vec<usize> = (0..steps.len()).filter(|&i| matches!(&steps[i], Planned::Run(s) if lane(s) == Lane::Light)).collect();
    let next = AtomicUsize::new(0);
    // Light steps not yet finished: a step that runs `alone` waits for it to reach zero.
    let light_left = AtomicUsize::new(light.len());
    let store = |i: usize, outcome: Outcome<T>| {
        results.lock().expect("results").insert(i, outcome);
    };
    std::thread::scope(|scope| {
        scope.spawn(begin);
        for _ in 0..workers.min(light.len()) {
            scope.spawn(|| {
                loop {
                    let n = next.fetch_add(1, Ordering::SeqCst);
                    let Some(&i) = light.get(n) else { break };
                    // Counted off even if the step panics, so a step waiting `alone` isn't left waiting.
                    let _counted = CountOff(&light_left);
                    if let Planned::Run(step) = &steps[i] {
                        store(i, Outcome::Ran(run(step)));
                    }
                }
            });
        }
        for (i, planned) in steps.iter().enumerate() {
            let Planned::Run(step) = planned else { continue };
            if lane(step) != Lane::Cargo {
                continue;
            }
            match step.gate.and_then(gate) {
                Some(why) => store(i, Outcome::GateClosed(why)),
                None => {
                    while step.alone && light_left.load(Ordering::SeqCst) > 0 {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                    store(i, Outcome::Ran(run(step)));
                }
            }
        }
    });
    let mut done = results.into_inner().expect("results");
    (0..steps.len()).map(|i| done.remove(&i).unwrap_or(Outcome::NotRun)).collect()
}

/// Counts one light step off when it ends, however it ends.
struct CountOff<'a>(&'a AtomicUsize);

impl Drop for CountOff<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A scope computed once, in the background, and waited for by the first step that needs it.
pub struct LazyScope<F: Fn() -> Scope> {
    cell: OnceLock<Scope>,
    compute: F,
}

impl<F: Fn() -> Scope> LazyScope<F> {
    pub fn new(compute: F) -> Self {
        LazyScope { cell: OnceLock::new(), compute }
    }

    /// The scope: computed here when nobody has started, awaited when somebody has.
    pub fn get(&self) -> &Scope {
        self.cell.get_or_init(&self.compute)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    fn run_step(label: &str, program: &str, gate: Option<Gate>) -> Planned {
        Planned::Run(Step { label: label.into(), program: program.into(), args: vec![], dir: None, stream: false, gate, alone: false })
    }

    #[test]
    fn scope_reads_the_two_keys_it_needs_and_nothing_else_is_a_scope() {
        let out = "lint=true\nmac=false\ndesktop=false\nlinux=false\nmacos=false\ntests=xtask\n";
        assert_eq!(Scope::parse(out), Some(Scope { linux: false, lint: true, tests: Some(vec!["xtask".to_owned()]), tests_linux: None }));
        assert_eq!(Scope::parse("linux=true\nlint=false\n"), Some(Scope { linux: true, lint: false, tests: None, tests_linux: None }));
        // A missing key, or a value that is neither word, is no answer: the caller runs everything.
        assert_eq!(Scope::parse("lint=true\n"), None);
        assert_eq!(Scope::parse("linux=maybe\nlint=true\n"), None);
        assert_eq!(Scope::parse(""), None);
        // `linux` is a key, not a suffix of one.
        assert_eq!(Scope::parse("xlinux=false\nlint=true\n"), None);
    }

    #[test]
    fn a_closed_gate_says_which_job_it_stands_for() {
        let linux_only = Scope { linux: true, lint: false, tests: None, tests_linux: None };
        assert_eq!(linux_only.closed(Gate::Linux), None);
        assert!(linux_only.closed(Gate::Lint).is_some_and(|w| w.contains("lint")));
        assert_eq!(Scope::EVERYTHING.closed(Gate::Linux), None);
        assert_eq!(Scope::EVERYTHING.closed(Gate::Lint), None);
    }

    #[test]
    fn cargo_steps_are_the_ones_that_build_in_target() {
        let step = |program: &str, args: &[&str]| Step {
            label: "x".into(),
            program: program.into(),
            args: args.iter().map(|a| (*a).into()).collect(),
            dir: None,
            stream: false,
            gate: None,
            alone: false,
        };
        assert_eq!(lane(&step("cargo", &["clippy"])), Lane::Cargo);
        // The tests run through the leak check: bash, with cargo as an argument.
        assert_eq!(lane(&step("bash", &["scripts/check-tmp-leaks.sh", "--", "cargo", "test"])), Lane::Cargo);
        assert_eq!(lane(&step("bash", &["-c", "cargo build --release -p simee && scripts/check-imports.sh"])), Lane::Cargo);
        assert_eq!(lane(&step("bash", &["scripts/lint.sh", "typos"])), Lane::Light);
        assert_eq!(lane(&step("python3", &["scripts/check-map.py"])), Lane::Light);
        assert_eq!(lane(&step("rustfmt", &["--check"])), Lane::Light);
    }

    #[test]
    fn a_grant_replaces_the_cpu_count() {
        assert_eq!(cores(Some("3"), 16), 3);
        for none in [None, Some(""), Some("0"), Some("-2"), Some("two")] {
            assert_eq!(cores(none, 16), 16, "{none:?}");
        }
    }

    #[test]
    fn half_the_cpus_run_light_steps_and_at_least_one() {
        assert_eq!([1, 2, 4, 8].map(light_workers), [1, 1, 2, 4]);
        assert_eq!(light_workers(0), 1);
    }

    /// Four light steps and two cargo ones, each sleeping: the wall time is the cargo lane's, the
    /// light steps overlap it, never more than `workers` at once, and results come back in plan order.
    #[test]
    fn light_steps_run_beside_the_cargo_lane_and_results_keep_plan_order() {
        let steps = vec![
            run_step("lint-a", "bash", None),
            run_step("build-1", "cargo", None),
            run_step("lint-b", "bash", None),
            run_step("lint-c", "bash", None),
            run_step("build-2", "cargo", None),
            run_step("lint-d", "bash", None),
        ];
        let running = AtomicUsize::new(0);
        let peak_light = AtomicUsize::new(0);
        let cargo_overlap = AtomicBool::new(false);
        let cargo_running = AtomicUsize::new(0);
        let order = Mutex::new(Vec::new());
        let run = |s: &Step| {
            let is_cargo = s.program == "cargo";
            if is_cargo {
                cargo_running.fetch_add(1, Ordering::SeqCst);
            } else {
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                peak_light.fetch_max(now, Ordering::SeqCst);
                if cargo_running.load(Ordering::SeqCst) > 0 {
                    cargo_overlap.store(true, Ordering::SeqCst);
                }
            }
            order.lock().expect("order").push(s.label.clone());
            std::thread::sleep(Duration::from_millis(120));
            if is_cargo {
                assert_eq!(cargo_running.fetch_sub(1, Ordering::SeqCst), 1, "two cargo steps at once");
            } else {
                running.fetch_sub(1, Ordering::SeqCst);
            }
            s.label.clone()
        };
        let start = Instant::now();
        let out = schedule(&steps, 2, &run, &|_| None, || {});
        let wall = start.elapsed();
        let names: Vec<String> = out
            .into_iter()
            .map(|o| match o {
                Outcome::Ran(l) => l,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(names, ["lint-a", "build-1", "lint-b", "lint-c", "build-2", "lint-d"]);
        assert!(cargo_overlap.load(Ordering::SeqCst), "no light step ran while a cargo step did");
        assert_eq!(peak_light.load(Ordering::SeqCst), 2, "the light lane is `workers` wide");
        let cargo_order: Vec<String> = order.lock().expect("order").iter().filter(|l| l.starts_with("build")).cloned().collect();
        assert_eq!(cargo_order, ["build-1", "build-2"], "cargo steps keep plan order");
        // Serial would be 6 x 120 ms = 720 ms; two lanes (cargo 240 ms, light 4 over 2 workers 240 ms).
        assert!(wall < Duration::from_millis(560), "the lanes didn't overlap: {wall:?}");
    }

    #[test]
    fn a_step_that_runs_alone_waits_for_every_light_step() {
        let tests =
            Step { label: "tests".into(), program: "cargo".into(), args: vec![], dir: None, stream: false, gate: None, alone: true };
        let steps =
            vec![run_step("lint-a", "bash", None), run_step("lint-b", "bash", None), run_step("fmt", "cargo", None), Planned::Run(tests)];
        let light_running = AtomicUsize::new(0);
        let light_done = AtomicUsize::new(0);
        let seen_by_tests = Mutex::new(None);
        let run = |s: &Step| match s.label.as_str() {
            "tests" => {
                *seen_by_tests.lock().expect("seen") = Some((light_running.load(Ordering::SeqCst), light_done.load(Ordering::SeqCst)));
            }
            "fmt" => {}
            _ => {
                light_running.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(150));
                light_running.fetch_sub(1, Ordering::SeqCst);
                light_done.fetch_add(1, Ordering::SeqCst);
            }
        };
        schedule(&steps, 2, &run, &|_| None, || {});
        assert_eq!(*seen_by_tests.lock().expect("seen"), Some((0, 2)), "the tests started while a light step ran");
    }

    #[test]
    fn a_step_behind_a_closed_gate_is_not_run_and_an_open_one_is() {
        let steps = vec![
            run_step("clippy", "cargo", Some(Gate::Linux)),
            run_step("clippy (aarch64-apple-darwin)", "cargo", Some(Gate::Lint)),
            run_step("fmt", "cargo", None),
            Planned::Skip { label: "wasm".into(), why: "x".into() },
        ];
        let ran = Mutex::new(Vec::new());
        let run = |s: &Step| ran.lock().expect("ran").push(s.label.clone());
        let scope = Scope { linux: true, lint: false, tests: None, tests_linux: None };
        let out = schedule(&steps, 1, &run, &|g| scope.closed(g), || {});
        assert_eq!(*ran.lock().expect("ran"), ["clippy", "fmt"]);
        assert!(matches!(out[0], Outcome::Ran(())));
        assert!(matches!(&out[1], Outcome::GateClosed(why) if why.contains("lint")));
        assert!(matches!(out[2], Outcome::Ran(())));
        assert_eq!(out[3], Outcome::NotRun);
    }

    #[test]
    fn the_tests_line_narrows_only_when_it_names_crates() {
        let tests = |line: &str| Scope::parse(&format!("linux=true\nlint=true\n{line}\n")).expect("scope").tests;
        assert_eq!(tests("tests=simee-prototype"), Some(vec!["simee-prototype".to_owned()]));
        assert_eq!(tests("tests=a b-c d_e").map(|t| t.len()), Some(3));
        // The whole workspace: `all`, an empty list with the Linux scope open, a bad token, no line.
        assert_eq!(tests("tests=all"), None);
        assert_eq!(tests("tests="), None);
        assert_eq!(tests("tests=a all"), None);
        assert_eq!(tests("tests=a;rm"), None);
        assert_eq!(Scope::parse("linux=true\nlint=true\n").expect("narrowed").tests, None);
    }

    #[test]
    fn narrowing_swaps_workspace_for_packages() {
        let args: Vec<String> = ["cargo", "nextest", "run", "--workspace", "--no-fail-fast"].map(String::from).to_vec();
        let narrowed = narrow_tests(&args, &["a".into(), "b".into()]).expect("narrowed");
        assert_eq!(narrowed, ["cargo", "nextest", "run", "-p", "a", "-p", "b", "--no-fail-fast"]);
        // Windows leaves xtask out of the workspace run; a narrowed run leaves it out too.
        let win: Vec<String> = ["cargo", "test", "--workspace", "--exclude", "xtask", "-q"].map(String::from).to_vec();
        assert_eq!(narrow_tests(&win, &["a".into(), "xtask".into()]).expect("narrowed"), ["cargo", "test", "-p", "a", "-q"]);
        // Nothing left to run, or nothing to replace: keep the step as planned.
        assert_eq!(narrow_tests(&win, &["xtask".into()]), None);
        assert_eq!(narrow_tests(&["cargo".to_owned()], &["a".into()]), None);
    }

    #[test]
    fn the_scope_is_computed_once_however_many_steps_ask() {
        let calls = AtomicUsize::new(0);
        let lazy = LazyScope::new(|| {
            calls.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(50));
            Scope { linux: false, lint: true, tests: None, tests_linux: None }
        });
        let steps = vec![run_step("clippy", "cargo", Some(Gate::Linux)), run_step("tests", "cargo", Some(Gate::Linux))];
        let out = schedule(&steps, 1, &|_: &Step| (), &|g| lazy.get().closed(g), || {
            lazy.get();
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(out.iter().all(|o| matches!(o, Outcome::GateClosed(_))));
    }

    /// The real script's answer parses: `ci-scope.py changes --all` (instant, every scope true) goes
    /// through the same spawn, stdin and parse as the probe of a real change, whose answers per path
    /// scripts/test-ci-scope.sh pins (a website file reaches no job, an `xtask` file reaches `linux`).
    #[test]
    fn the_real_scripts_output_parses_into_a_scope() {
        let root = crate::repo_root();
        if !Command::new("python3").arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success()) {
            return;
        }
        assert_eq!(Scope::probe_against(&root, &["--all"], &["website/src/main.rs".to_owned()]), Scope::EVERYTHING);
        // Nothing to compare against, or a revision git doesn't know, runs everything.
        assert_eq!(Scope::probe(&root, None, &["website/src/main.rs".to_owned()]), Scope::EVERYTHING);
        assert_eq!(Scope::probe(&root, Some("no-such-rev-here"), &["website/src/main.rs".to_owned()]), Scope::EVERYTHING);
    }
}
