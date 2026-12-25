//! `simee host-test` end to end (#4486): the fixture Gradle project `tests/fixtures/host-test`
//! (JUnit 3, JUnit 4 and Jupiter tests that pass, fail, error and are ignored, and classes that exit
//! the process, hang, crash it, touch `android.*`, don't load and that D8 refuses) through both backends:
//! Gradle's unit test task (stock) and, dexed by `scripts/host-art/test-dex.py` or by the method
//! itself, host ART (native). Skipped unless
//! `SIMEE_E2E_HOST_TEST=1`. Needs Linux x86_64, a JDK, `gradle` on the PATH (or the fixture's own
//! `gradlew`), an Android SDK in `ANDROID_HOME` with build-tools and `platforms;android-35`, and the
//! network the first time (the pinned runtime, `--install`, into that SDK's `simee/host-art`). The
//! framework test also needs `system-images;android-35;default;x86_64`.
//!
//! ```text
//! SIMEE_E2E_HOST_TEST=1 ANDROID_HOME=~/Android/Sdk cargo nextest run -p simee --test e2e_host_test --run-ignored all
//! ```

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

use serde_json::{Value, json};

fn enabled() -> bool {
    std::env::var("SIMEE_E2E_HOST_TEST").is_ok_and(|v| v == "1")
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().expect("the repository")
}

fn fixture() -> PathBuf {
    repo().join("apps/simee/tests/fixtures/host-test")
}

/// The dex of the fixture's tests and of what they need, made once per run.
fn dex() -> &'static (PathBuf, PathBuf) {
    static DEX: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    DEX.get_or_init(|| {
        let out = std::env::temp_dir().join(format!("simee-e2e-host-test-{}", std::process::id()));
        let r = Command::new("python3")
            .arg("-I")
            .arg(repo().join("scripts/host-art/test-dex.py"))
            .args(["--project"])
            .arg(fixture())
            .args(["--module", ":calc", "--out"])
            .arg(&out)
            .output()
            .expect("python3 runs");
        assert!(r.status.success(), "test-dex.py: {}{}", String::from_utf8_lossy(&r.stdout), String::from_utf8_lossy(&r.stderr));
        (out.join("tests.jar"), out.join("classpath.jar"))
    })
}

/// `simee host-test <args> --json`: the answer (the command exits non-zero for a run that didn't
/// pass, and prints it all the same) and the exit status.
fn host_test(args: &[&str]) -> (Value, Output) {
    let out = Command::new(env!("CARGO_BIN_EXE_simee")).arg("host-test").args(args).arg("--json").output().expect("simee runs");
    let text = String::from_utf8_lossy(&out.stdout);
    let v = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("simee host-test {args:?}: not JSON ({e}): {text}\n{}", String::from_utf8_lossy(&out.stderr)));
    (v, out)
}

fn native(extra: &[&str]) -> (Value, Output) {
    let (tests, classpath) = dex();
    let mut args = vec![
        "--install",
        "--backend",
        "native",
        "--tests",
        tests.to_str().expect("utf8"),
        "--classpath",
        classpath.to_str().expect("utf8"),
    ];
    args.extend(extra);
    host_test(&args)
}

fn stock(extra: &[&str]) -> (Value, Output) {
    let project = fixture();
    let mut args = vec!["--backend", "stock", "--project", project.to_str().expect("utf8"), "--module", ":calc"];
    args.extend(extra);
    host_test(&args)
}

/// `counts` of the classes named `*Test`: CalcTest (ok, failure, error, ignored), GreeterTest (two ok, failure,
/// ignored), LegacyTest (ok), OddNamesTest (ok, failure), OddNestTest and its nested class (two ok), OuterTest and
/// its nested classes (two ok, two ignored) and ShapesTest and its (five ok, one ignored).
const FIXTURE_TESTS: [u64; 5] = [23, 14, 3, 1, 5];

fn counts(v: &Value) -> [u64; 5] {
    ["tests", "ok", "failures", "errors", "ignored"].map(|k| v[k].as_u64().unwrap_or(u64::MAX))
}

/// The results sorted, the one order both backends can agree on.
fn sorted(mut v: Value) -> Value {
    v["results"].as_array_mut().expect("results").sort_by_key(|r| (r["class"].to_string(), r["test"].to_string()));
    v
}

#[test]
#[ignore = "needs SIMEE_E2E_HOST_TEST=1, a JDK, Gradle, an Android SDK and the network"]
fn both_backends_agree_on_the_fixture() {
    if !enabled() {
        return eprintln!("skipped: set SIMEE_E2E_HOST_TEST=1");
    }
    let filter = ["--filter", "fixture.*Test"];
    let (n, n_out) = native(&filter);
    let (s, s_out) = stock(&filter);
    assert_eq!((n["backend_used"].as_str(), s["backend_used"].as_str()), (Some("native"), Some("stock")));
    assert_eq!(counts(&n), FIXTURE_TESTS, "native: {n}");
    assert_eq!(counts(&s), counts(&n), "stock: {s}");
    assert!(!n_out.status.success() && !s_out.status.success(), "a run with failures exits non-zero");
    let (n, s) = (sorted(n), sorted(s));
    let diffs = sim_core::backend::parity_diff(&n, &s, sim_api::backend::parity_ignored("host_test"));
    assert!(diffs.is_empty(), "the two backends disagree: {diffs:#?}");
    // A stack's frames are each runtime's own; the throwable and its message, the first line, agree.
    for (a, b) in n["results"].as_array().expect("results").iter().zip(s["results"].as_array().expect("results")) {
        if matches!(a["status"].as_str(), Some("failure" | "error")) {
            let first = |r: &Value| r["stack"].as_str().and_then(|t| t.lines().next()).map(str::to_owned);
            assert_eq!(first(a), first(b), "{} {}", a["class"], a["test"]);
        }
    }
}

#[test]
#[ignore = "needs SIMEE_E2E_HOST_TEST=1, a JDK, Gradle, an Android SDK and the network"]
fn a_filter_and_a_shard_count_run_the_same_tests() {
    if !enabled() {
        return eprintln!("skipped: set SIMEE_E2E_HOST_TEST=1");
    }
    let (one, _) = native(&["--filter", "fixture.CalcTest#adds"]);
    assert_eq!((counts(&one), one["passed"].as_bool()), ([1, 1, 0, 0, 0], Some(true)), "{one}");
    let (two, out) = native(&["--filter", "fixture.*Test", "--jobs", "2"]);
    assert_eq!((counts(&two), two["shards"].as_u64()), (FIXTURE_TESTS, Some(2)), "{two}");
    assert!(!out.status.success());
    let (none, out) = native(&["--filter", "fixture.NoSuchTest"]);
    assert_eq!(none["status"], "no_tests", "{none}");
    assert!(!out.status.success(), "a run that found nothing is not a pass");
}

#[test]
#[ignore = "needs SIMEE_E2E_HOST_TEST=1, a JDK, Gradle, an Android SDK and the network"]
fn a_test_that_exits_hangs_or_crashes_is_reported_as_that() {
    if !enabled() {
        return eprintln!("skipped: set SIMEE_E2E_HOST_TEST=1");
    }
    let (exit, out) = native(&["--filter", "fixture.ExitCase"]);
    assert_eq!((exit["status"].as_str(), exit["passed"].as_bool()), (Some("exit"), Some(false)), "{exit}");
    assert_eq!(exit["ending"]["during"], json!({"class": "fixture.ExitCase", "test": "quits"}), "{exit}");
    assert!(!out.status.success());

    let started = std::time::Instant::now();
    let (hang, _) = native(&["--filter", "fixture.HangCase", "--timeout-s", "5"]);
    assert_eq!(hang["status"], "timeout", "{hang}");
    assert!(started.elapsed() < std::time::Duration::from_secs(40), "the hang was cut at its deadline: {:?}", started.elapsed());
    assert_eq!(hang["ending"]["during"]["test"], "spins");
    let pid = hang["pids"][0].as_u64().expect("the child's pid");
    assert!(!Path::new(&format!("/proc/{pid}")).exists(), "the hung child was killed");

    // The runtime's own abort (SIGABRT) and a kill nothing can answer (SIGKILL): each ends the process.
    for (test, signal) in [("aborts", 6), ("killed", 9)] {
        let (crash, _) = native(&["--filter", &format!("fixture.CrashCase#{test}"), "--timeout-s", "30"]);
        assert_eq!((crash["status"].as_str(), crash["passed"].as_bool()), (Some("crash"), Some(false)), "{test}: {crash}");
        assert_eq!(crash["ending"]["signal"], signal, "{test}: {crash}");
        assert_eq!(crash["ending"]["during"]["test"], test, "{test}: {crash}");
    }
}

#[test]
#[ignore = "needs SIMEE_E2E_HOST_TEST=1, a JDK, Gradle, an Android SDK and the network"]
fn a_project_and_a_module_run_on_host_art_with_no_dex_given() {
    if !enabled() {
        return eprintln!("skipped: set SIMEE_E2E_HOST_TEST=1");
    }
    let project = fixture();
    let (v, _) = host_test(&["--install", "--project", project.to_str().expect("utf8"), "--module", ":calc", "--filter", "fixture.*Test"]);
    assert_eq!((v["backend_used"].as_str(), counts(&v)), (Some("native"), FIXTURE_TESTS), "{v}");
    assert!(v["prepare_ms"].is_u64(), "{v}");
}

#[test]
#[ignore = "needs SIMEE_E2E_HOST_TEST=1, Bazel and the network"]
fn a_bazel_module_is_dexed_by_its_own_build() {
    if !enabled() {
        return eprintln!("skipped: set SIMEE_E2E_HOST_TEST=1");
    }
    let project = repo().join("ondevice/android");
    let project = project.to_str().expect("utf8");
    let ask = |filter: &str| {
        host_test(&["--install", "--backend", "native", "--project", project, "--module", ":test-plan-validation", "--filter", filter]).0
    };
    let v = ask("*.TestPlanValidatorClockTest");
    assert_eq!((v["prepared_with"].as_str(), v["passed"].as_bool()), (Some("bazel"), Some(true)), "{v}");
    // A name no dex can hold.
    let name = "shared fixture cases reach the daemon's verdicts and messages";
    let v = ask(&format!("*.CoordinationParamsParityTest#{name}"));
    assert_eq!((counts(&v), v["results"][0]["test"].as_str()), ([1, 1, 0, 0, 0], Some(name)), "{v}");
}

#[test]
#[ignore = "needs SIMEE_E2E_HOST_TEST=1, a JDK, Gradle, an Android SDK and the network"]
fn no_class_is_missing_when_it_is_refused_or_does_not_load_or_the_process_dies_first() {
    if !enabled() {
        return eprintln!("skipped: set SIMEE_E2E_HOST_TEST=1");
    }
    let (refused, out) = native(&["--filter", "fixture.UndexableCase"]);
    assert_eq!((counts(&refused), refused["status"].as_str()), ([1, 0, 0, 1, 0], Some("failed")), "{refused}");
    assert_eq!(refused["results"][0]["class"], "fixture.UndexableCase");
    assert!(refused["results"][0]["stack"].as_str().is_some_and(|s| s.contains("D8 refused it") && s.contains("version")), "{refused}");
    assert!(!out.status.success());

    let (unloadable, _) = native(&["--filter", "fixture.UnloadableCase"]);
    assert_eq!((counts(&unloadable), unloadable["status"].as_str()), ([1, 0, 0, 1, 0], Some("failed")), "{unloadable}");
    assert!(unloadable["results"][0]["stack"].as_str().is_some_and(|s| s.contains("android/app/Activity")), "{unloadable}");

    // The first class kills the process: each of the others is an error, whether it was in the dex or could load.
    let (dead, _) = native(&["--filter", "fixture.*Case", "--timeout-s", "20", "--jobs", "1"]);
    assert_ne!(dead["status"], "passed", "{dead}");
    for class in ["CrashCase", "ExitCase", "FrameworkCase", "HangCase", "UndexableCase", "UnloadableCase"] {
        let of = |r: &&Value| r["class"] == format!("fixture.{class}") && r["status"] == "error";
        assert!(dead["results"].as_array().expect("results").iter().any(|r| of(&r)), "{class} isn't reported: {dead}");
    }
}

#[test]
#[ignore = "needs SIMEE_E2E_HOST_TEST=1, a JDK, Gradle, an Android SDK and the network"]
fn a_name_no_dex_can_hold_is_reported_and_filtered_by_as_the_source_has_it() {
    if !enabled() {
        return eprintln!("skipped: set SIMEE_E2E_HOST_TEST=1");
    }
    let nested = "fixture.OddNestTest$When, 'nested";
    for (filter, class, test) in [
        ("fixture.OddNamesTest#sums, 'twice(x)", "fixture.OddNamesTest", "sums, 'twice(x)"),
        ("fixture.OddNestTest#outer, 'runs", "fixture.OddNestTest", "outer, 'runs()"),
        (nested, nested, "inner(x)()"),
    ] {
        for jobs in ["1", "2"] {
            let (v, _) = native(&["--filter", filter, "--jobs", jobs]);
            assert_eq!((counts(&v), v["passed"].as_bool()), ([1, 1, 0, 0, 0], Some(true)), "{filter}: {v}");
            assert_eq!((v["results"][0]["class"].as_str(), v["results"][0]["test"].as_str()), (Some(class), Some(test)), "{v}");
        }
    }
}

#[test]
#[ignore = "needs SIMEE_E2E_HOST_TEST=1, a JDK, Gradle, an Android SDK and the network"]
fn nested_classes_and_classes_of_two_junits_lose_no_test() {
    if !enabled() {
        return eprintln!("skipped: set SIMEE_E2E_HOST_TEST=1");
    }
    let results = |v: &Value| -> Vec<(String, String, String)> {
        let text = |r: &Value, k: &str| r[k].as_str().unwrap_or_default().to_owned();
        let mut all: Vec<_> = v["results"]
            .as_array()
            .expect("results")
            .iter()
            .map(|r| (text(r, "class").replace("fixture.", ""), text(r, "test"), text(r, "status")))
            .collect();
        all.sort();
        all
    };
    let row = |c: &str, t: &str, s: &str| (c.to_owned(), t.to_owned(), s.to_owned());
    for jobs in ["1", "2"] {
        // The outer class's own test runs; the refused class and what Jupiter passed over for it are errors.
        let (v, _) = native(&["--filter", "fixture.NestCase", "--jobs", jobs]);
        let want = [row("NestCase", "<class>", "error"), row("NestCase", "outer()", "ok"), row("NestCase$Bad", "<class>", "error")];
        assert_eq!(results(&v), want, "{v}");
        let (v, _) = native(&["--filter", "*Good", "--jobs", jobs]);
        assert_eq!(results(&v), [row("NestCase$Good", "good()", "ok")], "{v}");
        let (v, _) = native(&["--filter", "fixture.MixedCase", "--jobs", jobs]);
        assert_eq!(results(&v), [row("MixedCase", "five()", "ok"), row("MixedCase", "four", "ok")], "{v}");
    }
}

#[test]
#[ignore = "needs SIMEE_E2E_HOST_TEST=1, a JDK, Gradle, an Android SDK with an API 35 x86_64 image and the network"]
fn tests_that_touch_the_framework_run_with_the_system_image() {
    if !enabled() {
        return eprintln!("skipped: set SIMEE_E2E_HOST_TEST=1");
    }
    let (v, out) = native(&["--filter", "fixture.FrameworkCase", "--framework"]);
    assert_eq!(v["runtime"]["profile"], "framework", "{v}");
    assert_eq!((counts(&v), v["passed"].as_bool()), ([4, 4, 0, 0, 0], Some(true)), "{v}\n{}", String::from_utf8_lossy(&out.stderr));
    // Without it the same tests can't find android.*: they error, and the run says so.
    let (bare, _) = native(&["--filter", "fixture.FrameworkCase"]);
    assert_eq!(bare["passed"], false, "{bare}");
}

#[test]
#[ignore = "needs SIMEE_E2E_HOST_TEST=1, a JDK, Gradle, an Android SDK and the network"]
fn the_report_is_a_line_per_failure_and_instrumentations_summary() {
    if !enabled() {
        return eprintln!("skipped: set SIMEE_E2E_HOST_TEST=1");
    }
    let (tests, classpath) = dex();
    let out = Command::new(env!("CARGO_BIN_EXE_simee"))
        .args(["host-test", "--install", "--backend", "native", "--filter", "fixture.CalcTest", "--tests"])
        .arg(tests)
        .arg("--classpath")
        .arg(classpath)
        .output()
        .expect("simee runs");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("FAILURE fixture.CalcTest#wrong") && text.contains("ERROR fixture.CalcTest#boom"), "{text}");
    assert!(text.contains("FAILURES!!! Tests run: 3, Failures: 2 [native:"), "{text}");
    assert!(!out.status.success());
}
