//! `simee host-test` (#4486): the `host_test` method (docs/api.md, docs/host-test.md). A module's
//! JUnit tests with no emulator (`--project`, `--module`): on host ART, or by the project's Bazel
//! target or Gradle unit test task; `--tests` gives host ART dex files made before. The report is a line per test that didn't pass, then
//! instrumentation's summary line; the command exits non-zero unless every test ran and passed, so
//! a CI step is the command itself. `--json` prints the method's answer instead.

use std::io::Write;

use anyhow::Result;
use serde_json::{Value, json};

/// `simee host-test`'s arguments.
#[derive(clap::Args)]
pub struct HostTestArgs {
    /// Dex, jar or APK files holding the test classes (repeat); `scripts/host-art/test-dex.py` makes them from a Gradle module.
    #[arg(long = "tests")]
    pub tests: Vec<String>,
    /// Dex the tests need: the app, its libraries and JUnit (repeat).
    #[arg(long = "classpath")]
    pub classpath: Vec<String>,
    /// `Class`, `Class#method` or `pkg.*`; `*` is any run of characters.
    #[arg(long)]
    pub filter: Option<String>,
    /// How long each test process may run (default 900).
    #[arg(long)]
    pub timeout_s: Option<u64>,
    /// Processes that share the test classes (default: the host's physical cores, 1 for one class; with Bazel, the target's own shards).
    #[arg(long)]
    pub jobs: Option<u64>,
    /// Put a system image's android.* (API 35 on Linux, 36 on a Mac) on the boot classpath, for tests that touch the framework
    /// (already on for an Android `--module` with no `--tests`).
    #[arg(long)]
    pub framework: bool,
    /// The system image for `--framework`, else the SDK's: API 35 x86_64 on Linux, API 36 arm64-v8a on a Mac.
    #[arg(long)]
    pub system_image: Option<String>,
    /// Fetch the pinned host ART runtime (about 92 MB kept of a 979 MB download; on a Mac 54 MB of 24 MB) if it isn't installed.
    #[arg(long)]
    pub install: bool,
    /// The project's directory: its tests are dexed for host ART, or run by its Bazel or Gradle build.
    #[arg(long)]
    pub project: Option<String>,
    /// The module, `:protocol` or `:playground:demos`.
    #[arg(long)]
    pub module: Option<String>,
    /// The Gradle unit test task, which Gradle then runs (default `testDebugUnitTest` for an Android module, else `test`).
    #[arg(long)]
    pub task: Option<String>,
    /// The directory the tests run in (default: the module's).
    #[arg(long)]
    pub cwd: Option<String>,
    /// auto, native (host ART) or stock (Bazel for a module with a Bazel package, else Gradle).
    #[arg(long)]
    pub backend: Option<String>,
    /// Print the method's JSON answer.
    #[arg(long)]
    pub json: bool,
}

/// The method's parameters from the flags: paths are named from this shell's directory, since the
/// server may run elsewhere.
pub fn params(a: &HostTestArgs) -> Result<Value> {
    let cwd = std::env::current_dir()?;
    let abs = |p: &String| cwd.join(p).to_string_lossy().into_owned();
    let mut p = json!({});
    let mut put = |k: &str, v: Value| p[k] = v;
    if !a.tests.is_empty() {
        put("tests", json!(a.tests.iter().map(abs).collect::<Vec<_>>()));
    }
    if !a.classpath.is_empty() {
        put("classpath", json!(a.classpath.iter().map(abs).collect::<Vec<_>>()));
    }
    for (k, v) in [("filter", &a.filter), ("module", &a.module), ("task", &a.task), ("backend", &a.backend)] {
        if let Some(v) = v {
            put(k, json!(v));
        }
    }
    for (k, v) in [("project", &a.project), ("cwd", &a.cwd), ("system_image", &a.system_image)] {
        if let Some(v) = v {
            put(k, json!(abs(v)));
        }
    }
    for (k, v) in [("timeout_s", a.timeout_s), ("jobs", a.jobs)] {
        if let Some(v) = v {
            put(k, json!(v));
        }
    }
    for (k, v) in [("framework", a.framework), ("install", a.install)] {
        if v {
            put(k, json!(true));
        }
    }
    Ok(p)
}

pub fn run(a: HostTestArgs, call: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write) -> Result<()> {
    let r = call("host_test", params(&a)?)?;
    if a.json {
        writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
    } else {
        write_report(&r, out)?;
    }
    if r["passed"] == json!(true) { Ok(()) } else { anyhow::bail!("{}", r["failure"].as_str().unwrap_or("the tests did not pass")) }
}

fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

/// `native`, or `stock` with the build tool that ran the tests.
fn path_ran(r: &Value) -> String {
    let tool = ["bazel", "gradle"].into_iter().find(|t| r[t].is_object()).map(|t| format!(" ({t})"));
    text(&r["backend_used"]) + &tool.unwrap_or_default()
}

/// A line per test that didn't pass (with the first lines of its stack), what ended the run if it
/// didn't end well, then the summary line and which backend ran.
pub fn write_report(r: &Value, out: &mut dyn Write) -> std::io::Result<()> {
    for t in r["results"].as_array().into_iter().flatten() {
        let status = text(&t["status"]);
        if status == "ok" {
            continue;
        }
        writeln!(out, "{} {}#{}", status.to_uppercase(), text(&t["class"]), text(&t["test"]))?;
        for line in t["stack"].as_str().unwrap_or("").lines().take(4) {
            writeln!(out, "    {line}")?;
        }
    }
    for n in r["notes"].as_array().into_iter().flatten() {
        writeln!(out, "note: {}", text(n))?;
    }
    let ending = &r["ending"];
    if ending["kind"] != "completed" {
        writeln!(
            out,
            "the run ended with {}{}",
            text(&ending["kind"]),
            ending["during"]["test"].as_str().map(|t| format!(" in `{t}`")).unwrap_or_default()
        )?;
    }
    writeln!(
        out,
        "{} [{}: {} ms, {} ok, {} failures, {} errors, {} ignored]",
        text(&r["summary"]),
        path_ran(r),
        text(&r["duration_ms"]),
        text(&r["ok"]),
        text(&r["failures"]),
        text(&r["errors"]),
        text(&r["ignored"])
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args() -> HostTestArgs {
        HostTestArgs {
            tests: vec![],
            classpath: vec![],
            filter: None,
            timeout_s: None,
            jobs: None,
            framework: false,
            system_image: None,
            install: false,
            project: None,
            module: None,
            task: None,
            cwd: None,
            backend: None,
            json: false,
        }
    }

    #[test]
    fn flags_become_the_methods_parameters_with_paths_from_this_directory() {
        let cwd = std::env::current_dir().expect("cwd");
        let p = params(&HostTestArgs {
            tests: vec!["t.jar".into()],
            classpath: vec!["a.jar".into(), "/abs/b.jar".into()],
            filter: Some("a.B#m".into()),
            timeout_s: Some(30),
            jobs: Some(2),
            framework: true,
            module: Some(":m".into()),
            project: Some("proj".into()),
            ..args()
        })
        .expect("params");
        assert_eq!(p["tests"], json!([cwd.join("t.jar")]));
        // An absolute path stays as it is, but for the drive Windows puts before it.
        let jar = p["classpath"][1].as_str().expect("a path");
        assert!(jar.ends_with("/abs/b.jar") && !jar.contains(&*cwd.to_string_lossy()), "{jar}");
        assert_eq!(
            (p["filter"].as_str(), p["timeout_s"].as_u64(), p["jobs"].as_u64(), p["framework"].as_bool()),
            (Some("a.B#m"), Some(30), Some(2), Some(true))
        );
        assert_eq!(p["project"], json!(cwd.join("proj")));
        assert!(p.get("install").is_none() && p.get("backend").is_none(), "what isn't asked for isn't sent");
    }

    #[test]
    fn the_report_lists_what_didnt_pass_and_ends_with_the_summary() {
        let r = json!({
            "summary": "FAILURES!!! Tests run: 2, Failures: 1", "backend_used": "native", "duration_ms": 1234, "ok": 1, "failures": 1, "errors": 0, "ignored": 0,
            "passed": false, "ending": {"kind": "completed"},
            "results": [
                {"class": "A", "test": "fine", "status": "ok"},
                {"class": "A", "test": "wrong", "status": "failure", "stack": "java.lang.AssertionError: x\n\tat A.wrong(A.java:9)"}
            ],
        });
        let mut out = Vec::new();
        write_report(&r, &mut out).expect("writes");
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.starts_with("FAILURE A#wrong\n    java.lang.AssertionError: x\n    \tat A.wrong(A.java:9)\n"), "{text}");
        assert!(
            text.ends_with("FAILURES!!! Tests run: 2, Failures: 1 [native: 1234 ms, 1 ok, 1 failures, 0 errors, 0 ignored]\n"),
            "{text}"
        );
        assert!(!text.contains("A#fine"));
    }

    #[test]
    fn a_run_that_didnt_end_says_how_and_in_which_test_and_the_command_fails() {
        let r = json!({
            "summary": "FAILURES!!! Tests run: 1, Failures: 1", "backend_used": "native", "duration_ms": 5, "ok": 0, "failures": 0, "errors": 1, "ignored": 0, "passed": false,
            "failure": "the test run ended with exit in `quits` instead of finishing",
            "ending": {"kind": "exit", "exit_code": 0, "during": {"class": "A", "test": "quits"}}, "results": [{"class": "A", "test": "quits", "status": "error", "stack": "the process exited"}],
        });
        let mut out = Vec::new();
        let e = run(
            args(),
            &mut |m, _| {
                assert_eq!(m, "host_test");
                Ok(r.clone())
            },
            &mut out,
        )
        .expect_err("not passed");
        assert!(e.to_string().contains("ended with exit in `quits`"), "{e}");
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.contains("the run ended with exit in `quits`") && text.contains("ERROR A#quits"), "{text}");
    }

    #[test]
    fn a_passing_run_succeeds_and_json_prints_the_answer() {
        let r = json!({"passed": true, "summary": "OK (1 test)", "backend_used": "stock", "bazel": {"target": "//m:tests"}, "duration_ms": 9, "ok": 1, "failures": 0, "errors": 0, "ignored": 0, "ending": {"kind": "completed"}, "results": []});
        let mut out = Vec::new();
        run(HostTestArgs { json: true, ..args() }, &mut |_, _| Ok(r.clone()), &mut out).expect("passes");
        assert_eq!(serde_json::from_slice::<Value>(&out).expect("json")["summary"], "OK (1 test)");
        let mut out = Vec::new();
        run(args(), &mut |_, _| Ok(r.clone()), &mut out).expect("passes");
        assert!(String::from_utf8(out).expect("utf8").starts_with("OK (1 test) [stock (bazel): 9 ms"));
    }
}
