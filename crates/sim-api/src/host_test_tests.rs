use std::os::unix::fs::PermissionsExt;

use serde_json::json;
use sim_core::backend::parity_diff;

use super::*;

fn dir(tag: &str) -> sim_core::scratch::Scratch {
    sim_core::scratch::Scratch::new(&format!("simee-host-test-{tag}"))
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn host(root: &Path) -> Host {
    Host {
        sdk_root: root.join("sdk"),
        runtime: Pinned { url: "file:///none", size: 1, sha256: "0000000000000000000000000000000000000000000000000000000000000000" },
        layoutlib: Pinned { url: "file:///none", size: 1, sha256: "0000000000000000000000000000000000000000000000000000000000000000" },
        work_root: root.join("work"),
        gate: None,
    }
}

fn executable(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
    std::fs::write(path, body).expect("script");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// The tree of the runtime's files under `dir`, with `script` as its `dalvikvm64`.
fn runtime_tree(dir: &Path, script: &str) {
    for f in host_art::FILES {
        let p = dir.join(f);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("dirs");
        std::fs::write(&p, "x").expect("file");
    }
    for d in host_art::DIRS {
        std::fs::create_dir_all(dir.join(d)).expect("dir");
    }
    let body = format!("#!/bin/sh\nwhile [ $# -gt 0 ]; do [ \"$1\" = --results ] && R=$2; shift; done\n{script}\n");
    executable(&dir.join("bin/dalvikvm64"), &body);
}

fn installed_runtime(root: &Path, script: &str) {
    runtime_tree(&root.join("sdk/simee/host-art").join(host_art::RELEASE), script);
}

/// A fake runtime that runs the four tests the fake Gradle reports.
const FOUR: &str = r#"
t() { printf '%s\n' "{\"event\":\"started\",\"class\":\"fx.CalcTest\",\"test\":\"$1\"}" >> $R
      printf '%s\n' "{\"event\":\"finished\",\"class\":\"fx.CalcTest\",\"test\":\"$1\",\"status\":\"$2\",\"ms\":$3$4}" >> $R; }
t adds ok 4
t wrong failure 12 ',"stack":"java.lang.AssertionError: expected:<4> but was:<5>\n\tat fx.CalcTest.wrong(CalcTest.java:9)"'
t boom error 1 ',"stack":"java.lang.IllegalStateException\n\tat fx.CalcTest.boom(CalcTest.java:13)"'
t later ignored 0
echo '{"event":"done","engines":["platform"]}' >> $R
echo "tests ran"
"#;

fn dex(root: &Path) -> PathBuf {
    let p = root.join("t.dex");
    std::fs::write(&p, b"dex\n039\0padding").expect("dex");
    p
}

const REPORT: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuite name="fx.CalcTest" tests="4" skipped="1" failures="2" errors="0" timestamp="2026-12-20T13:00:00" hostname="h" time="0.017">
  <testcase name="adds" classname="fx.CalcTest" time="0.004"/>
  <testcase name="wrong" classname="fx.CalcTest" time="0.012"><failure message="expected" type="java.lang.AssertionError">java.lang.AssertionError: expected:&lt;4&gt; but was:&lt;5&gt;
	at fx.CalcTest.wrong(CalcTest.java:9)
</failure></testcase>
  <testcase name="boom" classname="fx.CalcTest" time="0.001"><failure message="null" type="java.lang.IllegalStateException">java.lang.IllegalStateException
	at fx.CalcTest.boom(CalcTest.java:13)
</failure></testcase>
  <testcase name="later" classname="fx.CalcTest" time="0.000"><skipped/></testcase>
</testsuite>"#;

/// A project with module `m` whose `gradlew` writes `REPORT` under the module's test results and
/// exits 1, as Gradle does when a test fails.
fn gradle_project(root: &Path, script_tail: &str) -> PathBuf {
    let project = root.join("proj");
    std::fs::create_dir_all(project.join("m")).expect("module");
    std::fs::write(project.join("m/build.gradle.kts"), "plugins { java }").expect("build file");
    let body = format!(
        "#!/bin/sh\necho \"gradle $@\"\nmkdir -p m/build/test-results/test\ncat > m/build/test-results/test/TEST-fx.CalcTest.xml <<'EOF'\n{REPORT}\nEOF\n{script_tail}\n"
    );
    executable(&project.join("gradlew"), &body);
    project
}

fn call(host: &Host, p: Value) -> Result<Value, String> {
    run_with(host, &p)
}

#[test]
fn a_call_is_checked_before_anything_runs() {
    let ok = |p: Value| Request::parse(&p).map(|_| ());
    assert!(ok(json!({"tests": ["/a.dex"]})).is_ok());
    let r = Request::parse(&json!({"tests": "/a.dex", "classpath": ["/b.jar"], "filter": "a.B#m", "timeout_s": 5, "jobs": 3, "framework": true, "module": ":a:b", "task": "test"})).expect("parses");
    assert_eq!((r.tests.len(), r.classpath.len(), r.jobs, r.timeout, r.framework), (1, 1, 3, Duration::from_secs(5), true));
    for (what, p, needle) in [
        ("zero timeout", json!({"tests": "/a", "timeout_s": 0}), "timeout_s"),
        ("a huge timeout", json!({"tests": "/a", "timeout_s": 999_999}), "timeout_s"),
        ("too many jobs", json!({"tests": "/a", "jobs": 99}), "jobs"),
        ("zero jobs", json!({"tests": "/a", "jobs": 0}), "jobs"),
        ("a bad filter", json!({"tests": "/a", "filter": "a. b"}), "Class#method"),
        ("a bad module", json!({"tests": "/a", "module": "a/b"}), "Gradle project path"),
        ("a bad task", json!({"tests": "/a", "task": "test; id"}), "task"),
        ("a non-path test", json!({"tests": [1]}), "`tests`"),
        ("framework not a bool", json!({"tests": "/a", "framework": "yes"}), "framework"),
    ] {
        let e = ok(p).expect_err(what);
        assert!(e.contains(needle), "{what}: {e}");
    }
}

#[test]
fn nothing_to_run_is_refused_with_both_ways_to_say_it() {
    let d = dir("nothing");
    let e = call(&host(&d), json!({})).expect_err("no inputs");
    assert!(e.contains("`tests`") && e.contains("`project` and `module`"), "{e}");
}

#[test]
fn native_runs_the_runtime_over_the_tests_and_says_so() {
    let d = dir("native");
    installed_runtime(&d, FOUR);
    let v = call(&host(&d), json!({"tests": [dex(&d)], "backend": "native"})).expect("runs");
    assert_eq!(v["backend_used"], "native");
    assert_eq!((v["status"].as_str(), v["passed"].as_bool(), v["tests"].as_u64()), (Some("failed"), Some(false), Some(4)));
    assert_eq!(
        (v["ok"].as_u64(), v["failures"].as_u64(), v["errors"].as_u64(), v["ignored"].as_u64()),
        (Some(1), Some(1), Some(1), Some(1))
    );
    assert_eq!(v["summary"], "FAILURES!!! Tests run: 3, Failures: 2");
    assert_eq!(v["runtime"]["release"], host_art::RELEASE);
    assert_eq!(v["runtime"]["profile"], "jvm");
    assert_eq!(v["shards"], 1);
    assert_eq!(v["pids"].as_array().map(Vec::len), Some(1));
    assert!(v["output"].as_str().is_some_and(|o| o.contains("tests ran")), "{}", v["output"]);
    assert!(v["results"][1]["stack"].as_str().is_some_and(|s| s.contains("CalcTest.java:9")));
    assert!(std::fs::read_dir(d.join("work")).map_or(true, |mut e| e.next().is_none()), "the scratch directory is removed");
    assert_eq!(crate::failure::of("host_test", &json!({}), &v).as_deref(), Some("1 test(s) failed and 1 errored of 4 run"));
}

#[test]
fn a_passing_run_is_passed_and_has_no_failure() {
    let d = dir("pass");
    installed_runtime(
        &d,
        "echo '{\"event\":\"started\",\"class\":\"A\",\"test\":\"t\"}' >> $R\necho '{\"event\":\"finished\",\"class\":\"A\",\"test\":\"t\",\"status\":\"ok\",\"ms\":1}' >> $R\necho '{\"event\":\"done\",\"engines\":[\"junit4\"]}' >> $R",
    );
    let v = call(&host(&d), json!({"tests": [dex(&d)]})).expect("runs");
    assert_eq!((v["status"].as_str(), v["passed"].as_bool(), v["summary"].as_str()), (Some("passed"), Some(true), Some("OK (1 test)")));
    assert_eq!(crate::failure::of("host_test", &json!({}), &v), None);
}

#[test]
fn a_test_that_exits_the_process_or_hangs_is_reported_as_that() {
    let d = dir("exit");
    installed_runtime(&d, "echo '{\"event\":\"started\",\"class\":\"A\",\"test\":\"quits\"}' >> $R\nexit 0");
    let v = call(&host(&d), json!({"tests": [dex(&d)]})).expect("runs");
    assert_eq!((v["status"].as_str(), v["passed"].as_bool()), (Some("exit"), Some(false)));
    assert_eq!(v["ending"]["during"]["test"], "quits");
    assert_eq!(v["results"][0]["status"], "error");
    assert!(crate::failure::of("host_test", &json!({}), &v).is_some_and(|f| f.contains("exit") && f.contains("quits")));

    let d = dir("hang");
    installed_runtime(&d, "echo '{\"event\":\"started\",\"class\":\"A\",\"test\":\"spins\"}' >> $R\nsleep 60");
    let v = call(&host(&d), json!({"tests": [dex(&d)], "timeout_s": 1})).expect("runs");
    assert_eq!(v["status"], "timeout");
    assert_eq!(v["ending"]["timeout_s"], 1);
    assert!(v["wall_ms"].as_u64().is_some_and(|ms| ms < 20_000), "{}", v["wall_ms"]);
}

#[test]
fn a_runtime_that_is_not_installed_says_how_to_install_it() {
    let d = dir("missing");
    let mut h = host(&d);
    h.runtime = provision::RUNTIME;
    let e = call(&h, json!({"tests": [dex(&d)], "backend": "native"})).expect_err("not installed");
    assert!(e.contains("install: true") && e.contains("MB download") && e.contains("92 MB installed"), "{e}");
}

#[test]
fn install_fetches_the_pinned_runtime_once_and_runs_on_it() {
    let d = dir("install");
    // The pinned archive, served from a file: the runtime's files under `<release>/`.
    let tree = d.join("tree").join(host_art::RELEASE);
    runtime_tree(&tree, FOUR);
    let archive = d.join("art.tar.gz");
    assert!(
        std::process::Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(d.join("tree"))
            .arg(host_art::RELEASE)
            .status()
            .expect("tar")
            .success()
    );
    let mut h = host(&d);
    h.runtime = Pinned {
        url: leak(format!("file://{}", archive.display())),
        size: std::fs::metadata(&archive).expect("meta").len(),
        sha256: leak(emu_sdk::tracing::sha256_file(&archive).expect("sha")),
    };
    let v = call(&h, json!({"tests": [dex(&d)], "install": true})).expect("installs and runs");
    assert_eq!(v["backend_used"], "native");
    assert_eq!(v["tests"], 4);
    assert!(h.sdk().installed_host_art(host_art::RELEASE).is_some());
    // Kept: a second call needs no archive and no `install`.
    std::fs::remove_file(&archive).expect("remove archive");
    let again = call(&h, json!({"tests": [dex(&d)]})).expect("runs again");
    assert_eq!(again["tests"], 4);
}

#[test]
fn another_host_answers_unsupported_and_auto_goes_to_stock() {
    let d = dir("gate");
    let mut h = host(&d);
    h.gate = Some(("macos".into(), "aarch64".into()));
    let e = call(&h, json!({"tests": [dex(&d)], "backend": "native"})).expect_err("macOS");
    assert!(e.contains("unsupported") && e.contains("Linux x86_64 only") && e.contains("macos"), "{e}");
    let project = gradle_project(&d, "exit 1");
    let v = call(&h, json!({"tests": [dex(&d)], "project": project, "module": "m"})).expect("falls back");
    assert_eq!(v["backend_used"], "stock");
    assert!(
        v["fallback_reason"].as_str().is_some_and(|r| r.contains("native") && r.contains("Linux x86_64 only")),
        "{}",
        v["fallback_reason"]
    );
    let both = call(&h, json!({"tests": [dex(&d)]})).expect_err("nothing else to run");
    assert!(both.contains("Linux x86_64 only") || both.contains("neither"), "{both}");
}

#[test]
fn stock_runs_gradles_task_and_reads_its_reports_though_it_exits_one() {
    let d = dir("stock");
    let project = gradle_project(&d, "exit 1");
    let v = call(&host(&d), json!({"project": project, "module": ":m", "filter": "fx.CalcTest#adds", "backend": "stock"})).expect("runs");
    assert_eq!(v["backend_used"], "stock");
    assert_eq!(
        (v["status"].as_str(), v["tests"].as_u64(), v["failures"].as_u64(), v["errors"].as_u64(), v["ignored"].as_u64()),
        (Some("failed"), Some(4), Some(1), Some(1), Some(1))
    );
    let command = v["gradle"]["command"].as_str().expect("command");
    assert!(
        command.contains("--no-build-cache") && command.contains(":m:cleanTest :m:test") && command.ends_with("--tests fx.CalcTest.adds"),
        "{command}"
    );
    assert_eq!(v["gradle"]["task"], ":m:test");
    assert!(v["output"].as_str().is_some_and(|o| o.contains("gradle --console=plain")), "{}", v["output"]);
    assert!(v["notes"].as_array().is_some_and(|n| n.iter().any(|x| x.as_str().is_some_and(|s| s.contains("assumption")))));
}

#[test]
fn stock_defaults_the_task_from_the_modules_plugins() {
    let d = dir("task");
    let project = gradle_project(&d, "exit 1");
    std::fs::write(project.join("m/build.gradle.kts"), "plugins { id(\"com.android.library\") }").expect("build file");
    // The fake writes only `test`'s reports, so no reports come for the Android task: the error says where it looked.
    let e = call(&host(&d), json!({"project": project, "module": "m", "backend": "stock"})).expect_err("no reports");
    assert!(e.contains("build/test-results/testDebugUnitTest") && e.contains("exit 1"), "{e}");
}

#[test]
fn gradle_that_writes_no_report_is_an_error_with_its_last_lines() {
    let d = dir("noreports");
    let project = d.join("proj");
    std::fs::create_dir_all(project.join("m")).expect("module");
    executable(
        &project.join("gradlew"),
        "#!/bin/sh\necho 'FAILURE: Build failed with an exception.'\necho 'Could not resolve junit:junit:4.13.2'\nexit 1\n",
    );
    let e = call(&host(&d), json!({"project": project, "module": "m", "backend": "stock"})).expect_err("no reports");
    assert!(e.contains("wrote no test reports") && e.contains("Could not resolve junit"), "{e}");
}

#[test]
fn stock_needs_a_project_and_a_module_and_native_needs_tests() {
    let d = dir("needs");
    let e = call(&host(&d), json!({"project": d.join("proj"), "backend": "stock"})).expect_err("no module");
    assert!(e.contains("`module`"), "{e}");
    let e = call(&host(&d), json!({"project": d.join("nope"), "module": "m", "backend": "stock"})).expect_err("no project dir");
    assert!(e.contains("isn't a directory"), "{e}");
    let project = gradle_project(&d, "exit 0");
    let e = call(&host(&d), json!({"project": project, "module": "m", "backend": "native"})).expect_err("no tests");
    assert!(e.contains("native needs `tests`"), "{e}");
    let e = call(&host(&d), json!({"project": project, "module": "gone", "backend": "stock"})).expect_err("no module dir");
    assert!(e.contains("has no directory"), "{e}");
}

#[test]
fn the_two_backends_agree_on_the_same_tests() {
    let d = dir("agree");
    installed_runtime(&d, FOUR);
    let project = gradle_project(&d, "exit 1");
    let h = host(&d);
    let native = call(&h, json!({"tests": [dex(&d)], "backend": "native"})).expect("native");
    let stock = call(&h, json!({"project": project, "module": "m", "backend": "stock"})).expect("stock");
    // What legitimately differs: how long each took, what each printed and ran, and the report's own fields.
    let ignore = crate::backend::parity_ignored("host_test");
    let sorted = |mut v: Value| {
        v["results"].as_array_mut().expect("results").sort_by_key(|r| (r["class"].to_string(), r["test"].to_string()));
        v
    };
    let diffs = parity_diff(&sorted(native), &sorted(stock), ignore);
    assert!(diffs.is_empty(), "the two backends disagree: {diffs:#?}");
}

#[test]
fn the_framework_needs_an_image_and_an_api_host_art_can_stand_in_for() {
    let d = dir("framework");
    installed_runtime(&d, FOUR);
    let e = call(&host(&d), json!({"tests": [dex(&d)], "framework": true, "backend": "native"})).expect_err("no layoutlib");
    assert!(e.contains("layoutlib's native runtime isn't installed") && e.contains("install: true"), "{e}");
    // With it installed, the next thing missing is an image.
    let ll = d.join("sdk/simee/host-art/layoutlib-15.0.1/data/linux/lib64");
    std::fs::create_dir_all(&ll).expect("dirs");
    std::fs::write(ll.join("libandroid_runtime.so"), "so").expect("lib");
    let e = call(&host(&d), json!({"tests": [dex(&d)], "framework": true, "backend": "native"})).expect_err("no image");
    assert!(e.contains("no API 35 x86_64 system image") && e.contains("emu -provision 35"), "{e}");
    let e = call(&host(&d), json!({"tests": [dex(&d)], "framework": true, "api": 36, "backend": "native"})).expect_err("API 36");
    assert!(e.contains("Android 16 host ART"), "{e}");
    let e = call(&host(&d), json!({"tests": [dex(&d)], "framework": true, "system_image": d.join("none.img"), "backend": "native"}))
        .expect_err("no file");
    assert!(e.contains("none.img"), "{e}");
}

#[test]
fn a_zip_of_class_files_is_refused_before_a_process_starts() {
    let d = dir("classes");
    installed_runtime(&d, FOUR);
    let jar = d.join("t.jar");
    let bytes = emu_sdk::testing::stored_zip(&[("a/B.class", b"x".as_slice())]);
    std::fs::write(&jar, bytes).expect("jar");
    let e = call(&host(&d), json!({"tests": [jar], "backend": "native"})).expect_err("classes");
    assert!(e.contains("Java class files, not dex") && e.contains("D8"), "{e}");
    assert!(std::fs::read_dir(d.join("work")).is_err(), "no scratch directory was made");
}

#[test]
fn images_are_found_by_api_with_default_first() {
    let d = dir("images");
    for tag in ["google_apis", "default"] {
        let p = d.join(format!("sdk/system-images/android-35/{tag}/x86_64/system.img"));
        std::fs::create_dir_all(p.parent().expect("parent")).expect("dirs");
        std::fs::write(&p, "img").expect("img");
    }
    assert!(find_image(&d.join("sdk"), 35).is_some_and(|p| p.to_string_lossy().contains("/default/")));
    assert!(find_image(&d.join("sdk"), 34).is_none());
}

#[test]
fn the_catalog_classes_it_as_code_run_on_the_host_for_android_only() {
    assert_eq!(crate::catalog::effect("host_test"), Some(crate::catalog::Effect::Danger));
    assert!(crate::methods::platforms("host_test") == [Platform::Android]);
}
