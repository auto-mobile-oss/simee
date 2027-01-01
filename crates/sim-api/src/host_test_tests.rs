use serde_json::json;
use sim_core::backend::parity_diff;

use super::*;

/// The runtime of the host these fakes stand in for.
const LINUX: &Build = &host_art::LINUX_X86_64;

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
        python: None,
        bazel: None,
        // The host these fakes stand in for; `another_host_answers_unsupported...` names another.
        gate: Some(("linux".into(), "x86_64".into())),
    }
}

fn executable(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
    sim_core::script::write_script(path, body.strip_prefix("#!/bin/sh\n").expect("a shell script"));
}

/// The tree of the runtime's files under `dir`, with `script` as its `dalvikvm64`.
fn runtime_tree(dir: &Path, script: &str) {
    for f in LINUX.files {
        let p = dir.join(f);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("dirs");
        std::fs::write(&p, "x").expect("file");
    }
    for d in LINUX.dirs {
        std::fs::create_dir_all(dir.join(d)).expect("dir");
    }
    let body = format!("#!/bin/sh\nwhile [ $# -gt 0 ]; do [ \"$1\" = --results ] && R=$2; shift; done\n{script}\n");
    executable(&dir.join("bin/dalvikvm64"), &body);
}

fn installed_runtime(root: &Path, script: &str) {
    runtime_tree(&root.join("sdk/simee/host-art").join(LINUX.release), script);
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

/// A dex file with no classes in it: a header of zero counts.
fn empty_dex() -> Vec<u8> {
    let mut d = b"dex\n039\0".to_vec();
    d.resize(112, 0);
    d
}

fn dex(root: &Path) -> PathBuf {
    let p = root.join("t.dex");
    std::fs::write(&p, empty_dex()).expect("dex");
    p
}

/// A tests jar as `test-dex.py` writes one, holding `dex` and D8's refusals.
fn tests_jar(root: &Path, dex: &[u8], rejected: &str) -> PathBuf {
    let p = root.join("tests.jar");
    std::fs::write(&p, emu_sdk::testing::stored_zip(&[("classes.dex", dex), (host_test::REJECTED_ENTRY, rejected.as_bytes())]))
        .expect("jar");
    p
}

/// A `python3` that stands in for `test-dex.py`: it copies `tests` to where the script would write.
fn preparing(h: &mut Host, root: &Path, tests: &Path) {
    let python = root.join("python3");
    let t = tests.display();
    executable(
        &python,
        &format!(
            "#!/bin/sh\necho \"$@\" > {0}/prepare-args\nfor o; do :; done\ncp {t} $o/tests.jar\ncp {t} $o/classpath.jar\n",
            root.display()
        ),
    );
    h.python = Some(python);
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

/// One process unless the call says otherwise: the fake runtimes don't list classes.
fn call(host: &Host, mut p: Value) -> Result<Value, String> {
    if p.get("jobs").is_none() {
        p["jobs"] = json!(1);
    }
    run_with(host, &p)
}

#[test]
fn a_call_is_checked_before_anything_runs() {
    let ok = |p: Value| Request::parse(&p).map(|_| ());
    assert!(ok(json!({"tests": ["/a.dex"]})).is_ok());
    let r = Request::parse(&json!({"tests": "/a.dex", "classpath": ["/b.jar"], "filter": "a.B#m", "timeout_s": 5, "jobs": 3, "framework": true, "module": ":a:b", "task": "test"})).expect("parses");
    assert_eq!((r.tests.len(), r.classpath.len(), r.jobs, r.timeout, r.framework), (1, 1, Some(3), Duration::from_secs(5), Some(true)));
    for (what, p, needle) in [
        ("zero timeout", json!({"tests": "/a", "timeout_s": 0}), "timeout_s"),
        ("a huge timeout", json!({"tests": "/a", "timeout_s": 999_999}), "timeout_s"),
        ("too many jobs", json!({"tests": "/a", "jobs": 99}), "jobs"),
        ("zero jobs", json!({"tests": "/a", "jobs": 0}), "jobs"),
        ("a bad filter", json!({"tests": "/a", "filter": "a.b\n"}), "Class#method"),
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
    assert_eq!(v["runtime"]["release"], LINUX.release);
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
    assert!(v["duration_ms"].as_u64().is_some_and(|ms| ms < 20_000), "{}", v["duration_ms"]);
}

#[test]
fn a_runtime_that_is_not_installed_says_how_to_install_it() {
    let d = dir("missing");
    let mut h = host(&d);
    h.runtime = provision::RUNTIME_LINUX;
    let e = call(&h, json!({"tests": [dex(&d)], "backend": "native"})).expect_err("not installed");
    assert!(e.contains("install: true") && e.contains("MB download") && e.contains("87 MB installed"), "{e}");
    assert!(e.contains("host_app_setup"), "{e}");
}

#[test]
fn install_fetches_the_pinned_runtime_once_and_runs_on_it() {
    let d = dir("install");
    // The pinned archive, served from a file: the runtime's files under `<release>/`.
    let tree = d.join("tree").join(LINUX.release);
    runtime_tree(&tree, FOUR);
    let archive = d.join("art.tar.gz");
    assert!(
        std::process::Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(d.join("tree"))
            .arg(LINUX.release)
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
    assert!(h.sdk().installed_host_art(LINUX).is_some());
    // Kept: a second call needs no archive and no `install`.
    std::fs::remove_file(&archive).expect("remove archive");
    let again = call(&h, json!({"tests": [dex(&d)]})).expect("runs again");
    assert_eq!(again["tests"], 4);
}

#[test]
fn another_host_answers_unsupported_and_auto_goes_to_stock() {
    let d = dir("gate");
    let mut h = host(&d);
    h.gate = Some(("linux".into(), "aarch64".into()));
    let e = call(&h, json!({"tests": [dex(&d)], "backend": "native"})).expect_err("arm64 Linux");
    assert!(e.contains("unsupported") && e.contains("Apple silicon Macs only") && e.contains("linux aarch64"), "{e}");
    let project = gradle_project(&d, "exit 1");
    let v = call(&h, json!({"tests": [dex(&d)], "project": project, "module": "m"})).expect("falls back");
    assert_eq!(v["backend_used"], "stock");
    assert!(
        v["fallback_reason"].as_str().is_some_and(|r| r.contains("native") && r.contains("Apple silicon Macs only")),
        "{}",
        v["fallback_reason"]
    );
    let both = call(&h, json!({"tests": [dex(&d)]})).expect_err("nothing else to run");
    assert!(both.contains("Apple silicon Macs only") || both.contains("neither"), "{both}");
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
    assert!(e.contains("host ART isn't installed") && e.contains("install: true"), "{e}");
    let e = call(&host(&d), json!({"project": project, "backend": "native"})).expect_err("no module");
    assert!(e.contains("native, with no `tests`, needs `module`"), "{e}");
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
    let ll = d.join("sdk/simee/host-art/layoutlib-16.0.1/data/linux/lib64");
    std::fs::create_dir_all(&ll).expect("dirs");
    std::fs::write(ll.join("libandroid_runtime.so"), "so").expect("lib");
    let e = call(&host(&d), json!({"tests": [dex(&d)], "framework": true, "backend": "native"})).expect_err("no image");
    assert!(e.contains("no API 36 x86_64 system image") && e.contains("emu -provision 36"), "{e}");
    let e = call(&host(&d), json!({"tests": [dex(&d)], "framework": true, "api": 37, "backend": "native"})).expect_err("API 37");
    assert!(e.contains("needs a newer host ART"), "{e}");
    let e = call(&host(&d), json!({"tests": [dex(&d)], "framework": true, "api": 35, "backend": "native"})).expect_err("API 35");
    assert!(e.contains("older than the runtime"), "{e}");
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
        let p = d.join(format!("sdk/system-images/android-36/{tag}/x86_64/system.img"));
        std::fs::create_dir_all(p.parent().expect("parent")).expect("dirs");
        std::fs::write(&p, "img").expect("img");
    }
    assert!(find_image(&d.join("sdk"), LINUX.profile).is_some_and(|p| p.to_string_lossy().contains("/default/")));
    assert!(find_image(&d.join("sdk"), host_art::MACOS_ARM64.profile).is_none());
}

#[test]
fn the_catalog_classes_it_as_code_run_on_the_host_for_android_only() {
    assert_eq!(crate::catalog::effect("host_test"), Some(crate::catalog::Effect::Danger));
    assert!(crate::methods::platforms("host_test") == [Platform::Android]);
}

#[test]
fn a_project_and_a_module_are_dexed_and_run_on_host_art() {
    let d = dir("prepare");
    installed_runtime(&d, FOUR);
    let project = gradle_project(&d, "exit 1");
    let mut h = host(&d);
    preparing(&mut h, &d, &tests_jar(&d, &empty_dex(), "[]"));
    let v = call(&h, json!({"project": project, "module": "m"})).expect("runs");
    assert_eq!((v["backend_used"].as_str(), v["tests"].as_u64()), (Some("native"), Some(4)), "{v}");
    assert!(v["prepare_ms"].is_u64() && v.get("fallback_reason").is_none(), "{v}");
    assert_eq!(v["runtime"]["profile"], "jvm", "a module with no Android plugin needs no framework");
    let args = std::fs::read_to_string(d.join("prepare-args")).expect("args");
    assert!(args.contains("--module :m --task test --api 35"), "{args}");
    assert!(std::fs::read_dir(d.join("work")).expect("work").next().is_none(), "the dex went with the call");
    // An Android module gets the framework, so it needs layoutlib and an image, and says so before it builds.
    std::fs::remove_file(d.join("prepare-args")).expect("remove");
    std::fs::write(project.join("m/build.gradle.kts"), "plugins { id(\"com.android.library\") }").expect("build file");
    let e = call(&h, json!({"project": project, "module": "m", "backend": "native"})).expect_err("no layoutlib");
    assert!(e.contains("layoutlib") && !d.join("prepare-args").exists(), "{e}");
    let v = call(&h, json!({"project": project, "module": "m", "backend": "native", "framework": false})).expect("runs without");
    assert_eq!(v["runtime"]["profile"], "jvm");
}

#[test]
fn a_module_that_does_not_dex_goes_to_stock_with_the_reason() {
    let d = dir("noprep");
    installed_runtime(&d, FOUR);
    let project = gradle_project(&d, "exit 1");
    let mut h = host(&d);
    let python = d.join("python3");
    executable(&python, "#!/bin/sh\necho 'test-dex: d8 failed: boom' >&2\nexit 1\n");
    h.python = Some(python);
    let v = call(&h, json!({"project": project, "module": "m"})).expect("falls back");
    assert_eq!(v["backend_used"], "stock");
    assert!(v["fallback_reason"].as_str().is_some_and(|r| r.contains("d8 failed: boom")), "{v}");
}

#[test]
fn robolectric_tests_send_the_whole_call_to_stock_and_native_names_them() {
    let d = dir("robolectric");
    installed_runtime(&d, FOUR);
    let project = gradle_project(&d, "exit 1");
    let mut h = host(&d);
    let jar = tests_jar(&d, sim_core::dex_classes::FIXTURE, "[]");
    preparing(&mut h, &d, &jar);
    let e = call(&h, json!({"tests": jar, "backend": "native"})).expect_err("Robolectric");
    assert!(e.contains("issue 4692") && e.contains("t.CustomTest, t.DirectTest, t.ExtTest, t.InheritsTest"), "{e}");
    let v = call(&h, json!({"project": project, "module": "m"})).expect("falls back");
    assert_eq!(v["backend_used"], "stock");
    assert!(v["fallback_reason"].as_str().is_some_and(|r| r.contains("Robolectric") && r.contains("t.DirectTest")), "{v}");
    let v = call(&h, json!({"tests": jar, "backend": "native", "filter": "t.PlainTest"})).expect("the rest run");
    assert_eq!(v["backend_used"], "native");
}

#[test]
fn a_class_d8_refused_fails_the_run_by_name() {
    let d = dir("rejected");
    installed_runtime(
        &d,
        "echo '{\"event\":\"started\",\"class\":\"A\",\"test\":\"t\"}' >> $R\necho '{\"event\":\"finished\",\"class\":\"A\",\"test\":\"t\",\"status\":\"ok\",\"ms\":1}' >> $R\necho '{\"event\":\"done\",\"engines\":[]}' >> $R",
    );
    let jar = tests_jar(&d, &empty_dex(), r#"[{"class": "x.OddTest", "reason": "Method name 'a,b' ...", "test": true}]"#);
    let v = call(&host(&d), json!({"tests": jar, "backend": "native"})).expect("runs");
    assert_eq!((v["status"].as_str(), v["ok"].as_u64(), v["errors"].as_u64()), (Some("failed"), Some(1), Some(1)), "{v}");
    let bad = &v["results"][1];
    assert_eq!((bad["class"].as_str(), bad["test"].as_str()), (Some("x.OddTest"), Some("<class>")));
    assert!(bad["stack"].as_str().is_some_and(|s| s.contains("D8 refused it: Method name 'a,b'")), "{bad}");
}

/// Host ART's own limits are no failure of the module's: `auto` runs it with Gradle and says why.
#[test]
fn auto_leaves_what_host_art_cannot_run_to_stock() {
    let d = dir("limits");
    installed_runtime(&d, FOUR);
    let project = gradle_project(&d, "exit 1");
    let mut h = host(&d);
    preparing(&mut h, &d, &tests_jar(&d, &empty_dex(), r#"[{"class": "x.OddTest", "reason": "a,b", "test": true}]"#));
    let v = call(&h, json!({"project": project, "module": "m"})).expect("falls back");
    assert_eq!(v["backend_used"], "stock");
    assert!(v["fallback_reason"].as_str().is_some_and(|r| r.contains("x.OddTest: a,b")), "{v}");
    let v = call(&h, json!({"project": project, "module": "m", "filter": "fx.*"})).expect("runs without it");
    assert_eq!(v["backend_used"], "native");
    let v = call(&h, json!({"project": project, "module": "m", "backend": "native"})).expect("runs the rest");
    assert_eq!(v["results"].as_array().and_then(|a| a.last()).map(|t| t["class"].clone()), Some(json!("x.OddTest")), "{v}");
}

const PASSING: &str = r#"<testsuite name="fx.OkTest"><testcase name="t" classname="fx.OkTest" time="0.001"/></testsuite>"#;

/// A project whose `gradlew` runs `script`; `$X` is where the reports go.
fn scripted_project(root: &Path, script: &str) -> PathBuf {
    let project = root.join("proj");
    std::fs::create_dir_all(project.join("m")).expect("module");
    executable(&project.join("gradlew"), &format!("#!/bin/sh\nX=m/build/test-results/test\n{script}\n"));
    project
}

#[test]
fn a_gradle_failure_that_no_test_explains_is_never_a_pass() {
    let d = dir("stock-died");
    let project =
        scripted_project(&d, &format!("mkdir -p $X; echo '{PASSING}' > $X/TEST-fx.OkTest.xml; echo 'Could not write XML'; exit 1"));
    let v = call(&host(&d), json!({"project": project, "module": "m", "backend": "stock"})).expect("answers");
    assert_eq!((v["status"].as_str(), v["passed"].as_bool(), v["ok"].as_u64()), (Some("exit"), Some(false), Some(1)), "{v}");
    assert!(v["notes"][0].as_str().is_some_and(|n| n.contains("Could not write XML")), "{v}");

    // A dead test process is that even when another test failed.
    let project = gradle_project(&d, "echo \"Process 'Gradle Test Executor 1' finished with non-zero exit value 134\"; exit 1");
    let v = call(&host(&d), json!({"project": project, "module": "m", "backend": "stock"})).expect("answers");
    assert_eq!((v["status"].as_str(), v["tests"].as_u64()), (Some("exit"), Some(4)), "{v}");
}

#[test]
fn an_earlier_runs_reports_are_never_this_runs() {
    let d = dir("stale");
    let project = scripted_project(&d, "echo 'e: Unresolved reference'; exit 1");
    let old = project.join("m/build/test-results/test");
    std::fs::create_dir_all(&old).expect("dirs");
    std::fs::write(old.join("TEST-fx.OkTest.xml"), PASSING).expect("old report");
    let e = call(&host(&d), json!({"project": project, "module": "m", "backend": "stock"})).expect_err("the build failed");
    assert!(e.contains("wrote no test reports") && e.contains("Unresolved reference"), "{e}");
}

#[test]
fn a_report_that_cannot_be_read_is_an_error_of_its_class() {
    let d = dir("torn");
    let project =
        scripted_project(&d, &format!("mkdir -p $X; echo '{PASSING}' > $X/TEST-fx.OkTest.xml; echo '<testsu' > $X/TEST-fx.TornTest.xml"));
    let v = call(&host(&d), json!({"project": project, "module": "m", "backend": "stock"})).expect("answers");
    assert_eq!((v["status"].as_str(), v["errors"].as_u64()), (Some("failed"), Some(1)), "{v}");
    assert_eq!(v["results"][1]["class"], "fx.TornTest");
}

#[test]
fn a_filter_that_matches_nothing_is_no_tests_in_stock_too() {
    let d = dir("nomatch");
    let project = scripted_project(&d, "echo 'No tests found for given includes: [x.Y](--tests filter)'; exit 1");
    let v = call(&host(&d), json!({"project": project, "module": "m", "backend": "stock", "filter": "x.Y"})).expect("answers");
    assert_eq!((v["status"].as_str(), v["passed"].as_bool()), (Some("no_tests"), Some(false)), "{v}");
}

#[test]
fn the_processes_default_to_the_hosts_cores_and_one_class_is_one_process() {
    let jobs = |p: Value| Request::parse(&p).expect("parses").jobs();
    let cores = run::default_jobs().min(MAX_JOBS as usize);
    assert!(cores >= 1);
    assert_eq!(jobs(json!({"tests": "/a"})), cores);
    assert_eq!(jobs(json!({"tests": "/a", "filter": "a.*"})), cores);
    assert_eq!(jobs(json!({"tests": "/a", "filter": "a.B#t*"})), 1);
    assert_eq!(jobs(json!({"tests": "/a", "filter": "a.B", "jobs": 3})), 3);
}

#[test]
fn auto_leaves_a_refused_nested_class_to_stock_when_the_filter_names_its_outer_one() {
    let d = dir("nested");
    installed_runtime(&d, FOUR);
    let project = gradle_project(&d, "exit 1");
    let mut h = host(&d);
    preparing(&mut h, &d, &tests_jar(&d, &empty_dex(), r#"[{"class": "f.NestTest$Bad", "reason": "a,b", "test": true}]"#));
    let ask = |backend: &str| call(&h, json!({"project": project, "module": "m", "filter": "f.NestTest", "backend": backend}));
    let v = ask("auto").expect("falls back");
    assert_eq!(v["backend_used"], "stock", "{v}");
    assert!(v["fallback_reason"].as_str().is_some_and(|r| r.contains("f.NestTest$Bad: a,b")), "{v}");
    let v = ask("native").expect("runs");
    assert!(v["results"].as_array().is_some_and(|r| r.iter().any(|t| t["class"] == "f.NestTest$Bad" && t["status"] == "error")), "{v}");
}

/// The hooks belong to the calling thread, and the shards run on others.
#[test]
fn a_cancel_stops_a_run_of_two_processes() {
    let d = dir("cancel2");
    installed_runtime(&d, "sleep 60");
    let bin = d.join("sdk/simee/host-art").join(LINUX.release).join("bin/dalvikvm64");
    executable(
        &bin,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do case \"$1\" in --results) R=$2;; --list) L=1;; esac; shift; done\n\
         if [ -n \"$L\" ]; then printf '%s\\n' '{\"event\":\"class\",\"name\":\"a.A\"}' '{\"event\":\"class\",\"name\":\"a.B\"}' '{\"event\":\"done\"}' >> $R; exit 0; fi\n\
         touch \"$(dirname \"$R\")/../../../up$(basename \"$(dirname \"$R\")\")\"\nsleep 60\n",
    );
    let (one, two) = (d.join("upshard-1"), d.join("upshard-2"));
    let hooks = crate::progress::CallHooks { progress: Box::new(|_| {}), canceled: Box::new(move || one.exists() && two.exists()) };
    let started = std::time::Instant::now();
    let e = crate::progress::with_call_hooks(hooks, || {
        call(&host(&d), json!({"tests": dex(&d), "backend": "native", "jobs": 2, "timeout_s": 30}))
    })
    .expect_err("canceled");
    assert!(e.contains("canceled") && started.elapsed() < Duration::from_secs(20), "{e} after {:?}", started.elapsed());
}

#[test]
fn two_stock_runs_of_a_module_take_turns_and_each_reads_its_own_reports() {
    let d = dir("turns");
    // Each run writes one report, named for its filter, and is slow to end.
    let project = scripted_project(
        &d,
        "for o; do :; done\nmkdir -p $X\nprintf '%s' \"<testsuite name=\\\"$o\\\"><testcase name=\\\"t\\\" classname=\\\"$o\\\" time=\\\"0\\\"/></testsuite>\" > $X/TEST-$o.xml\nsleep 1",
    );
    std::thread::scope(|s| {
        for class in ["fx.A", "fx.B", "fx.C"] {
            let (h, project) = (host(&d), &project);
            s.spawn(move || {
                let v = call(&h, json!({"project": project, "module": "m", "backend": "stock", "filter": class})).expect("runs");
                assert_eq!((v["tests"].as_u64(), v["results"][0]["class"].as_str()), (Some(1), Some(class)), "{v}");
            });
        }
    });
}

/// A Bazel workspace whose module `m` uses Robolectric, with a `bazel` that writes events and
/// two shards' files: records for the first, and for the second what `second` writes.
fn bazel_project(h: &mut Host, root: &Path, second: &str, exit: i32) -> PathBuf {
    let project = root.join("ws");
    let sources = project.join("m/src/test/kotlin");
    std::fs::create_dir_all(&sources).expect("module");
    for (file, text) in [
        ("MODULE.bazel", ""),
        (".bazelrc", "common:android --x\n"),
        ("m/BUILD.bazel", ""),
        ("m/src/test/kotlin/ATest.kt", "package fx\n\nimport org.robolectric.RobolectricTestRunner\n\nclass ATest {\n}\n"),
        ("m/src/test/kotlin/PlainTest.kt", "package fx\n\nclass PlainTest {\n}\n"),
    ] {
        std::fs::write(project.join(file), text).expect("file");
    }
    let bazel = root.join("bazel");
    let r = root.display();
    executable(
        &bazel,
        &format!(
            r#"#!/bin/sh
echo "$PWD $@" >> "{r}/bazel-args"
[ "$1" = query ] && {{ [ -f "{r}/no-target" ] && echo "ERROR: no such target" && exit 7; exit 0; }}
for a; do case $a in --build_event_json_file=*) E=${{a#*=}};; esac; done
result() {{ echo "{{\"id\":{{\"testResult\":{{\"label\":\"${{6:-//m:tests}}\",\"run\":1,\"shard\":$1}}}},\"testResult\":{{\"status\":\"$2\",\"testAttemptDurationMillis\":\"$3\",\"testActionOutput\":[{{\"name\":\"test.log\",\"uri\":\"file://{r}/log$1\"}},{{\"name\":\"$4\",\"uri\":\"file://{r}/out$1\"}}],\"executionInfo\":{{\"exitCode\":$5}}}}}}" >> "$E"; }}
echo '{{"event":"started","class":"fx.ATest","test":"t"}}
{{"event":"finished","class":"fx.ATest","test":"t","status":"ok","ms":1}}
{{"event":"done"}}' > "{r}/out1"
echo "tests ran" | tee "{r}/log1" > "{r}/log2"
result 1 PASSED 40 test.outputs/simee-results.jsonl 0
{second}
exit {exit}
"#
        ),
    );
    h.bazel = Some(bazel);
    project
}

#[test]
fn a_robolectric_module_with_a_bazel_package_runs_its_tests_target_and_no_gradle() {
    let d = dir("bazel");
    installed_runtime(&d, FOUR);
    let mut h = host(&d);
    // The second shard's JVM died in a test.
    let second = "echo '{\"event\":\"started\",\"class\":\"fx.BTest\",\"test\":\"quits\"}' > \"${0%/*}/out2\"\nresult 2 FAILED 90 test.outputs/simee-results.jsonl 134";
    let project = bazel_project(&mut h, &d, second, 3);
    let v = call(&h, json!({"project": project, "module": ":m", "jobs": 2, "timeout_s": 30})).expect("runs");
    assert_eq!((v["backend_used"].as_str(), v["status"].as_str(), v["shards"].as_u64()), (Some("stock"), Some("crash"), Some(2)), "{v}");
    assert!(v["fallback_reason"].as_str().is_some_and(|r| r.contains("use Robolectric, such as fx.ATest")), "{v}");
    assert_eq!((v["ending"]["signal"].as_u64(), v["ending"]["during"]["test"].as_str()), (Some(6), Some("quits")));
    assert_eq!((v["ok"].as_u64(), v["errors"].as_u64()), (Some(1), Some(1)));
    assert_eq!((v["bazel"]["target"].as_str(), v["bazel"]["test_ms"].as_u64()), (Some("//m:tests"), Some(90)));
    assert!(v["output"].as_str().is_some_and(|o| o.contains("--- shard 2 ---\ntests ran")), "{}", v["output"]);
    let ran = std::fs::read_to_string(d.join("bazel-args")).expect("args");
    let lines: Vec<&str> = ran.lines().collect();
    assert!(lines[0].contains("/ws query --config=android") && lines[0].ends_with("--output=xml tests(//m:tests)"), "{ran}");
    assert!(lines[1].contains("/ws test --config=android") && lines[1].contains("--test_timeout=30"), "{ran}");
    assert!(lines[1].contains("--test_sharding_strategy=forced=2"), "{ran}");
}

#[test]
fn a_target_with_another_runner_answers_from_bazels_xml() {
    let d = dir("bazel-xml");
    let mut h = host(&d);
    let second = format!("cat > \"${{0%/*}}/out2\" <<'EOF'\n{REPORT}\nEOF\nresult 2 FAILED 9 test.xml 1");
    let project = bazel_project(&mut h, &d, &second, 3);
    let v = call(&h, json!({"project": project, "module": "m", "backend": "stock"})).expect("runs");
    assert_eq!((v["status"].as_str(), v["ok"].as_u64(), v["failures"].as_u64()), (Some("failed"), Some(2), Some(1)), "{v}");
}

#[test]
fn a_target_that_failed_is_never_a_pass() {
    let done = "echo '{\"event\":\"done\"}' >> \"${0%/*}/out2\"";
    let ok = "echo '{\"event\":\"finished\",\"class\":\"fx.BTest\",\"test\":\"b\",\"status\":\"ok\",\"ms\":1}' > \"${0%/*}/out2\"";
    let records = "test.outputs/simee-results.jsonl";
    for (name, second, tests, code) in [
        // Its records reached their end with no bad test: it failed for a reason they don't give.
        ("done", format!("{ok}\n{done}\nresult 2 FAILED 9 {records} 1"), 2, 1),
        // The other target of a suite, whose shard has the same number.
        ("suite", format!("{ok}\n{done}\ncp \"${{0%/*}}/out2\" \"${{0%/*}}/out1\"\nresult 1 FAILED 9 {records} 1 //m:other"), 2, 1),
        ("nothing", "result 2 FAILED 9 nothing 1".to_owned(), 1, 1),
        // Bazel's exit code says one failed, and no event does.
        ("no-event", String::new(), 1, 3),
    ] {
        let d = dir(&format!("bazel-{name}"));
        let mut h = host(&d);
        let project = bazel_project(&mut h, &d, &second, 3);
        let v = call(&h, json!({"project": project, "module": "m", "backend": "stock"})).expect("runs");
        assert_eq!((v["passed"].as_bool(), v["status"].as_str()), (Some(false), Some("exit")), "{name}: {v}");
        assert_eq!((v["tests"].as_u64(), v["ending"]["exit_code"].as_i64()), (Some(tests), Some(code)), "{name}: {v}");
    }
}

#[test]
fn a_label_has_no_relative_part_whatever_the_project_was_called_by() {
    let d = dir("bazel-dots");
    let mut h = host(&d);
    let project = bazel_project(&mut h, &d, "", 0);
    // The workspace is above the project, so the `..` is in the label's part of the path.
    std::fs::create_dir_all(project.join("sub/m")).expect("module");
    std::fs::write(project.join("sub/m/BUILD.bazel"), "").expect("file");
    for (at, label) in [("m/..", "//m:tests"), ("sub/m/..", "//sub/m:tests"), ("sub/m/../../sub", "//sub/m:tests")] {
        let v = call(&h, json!({"project": project.join(at), "module": ":m", "backend": "stock"})).expect("runs");
        assert_eq!((v["bazel"]["target"].as_str(), v["passed"].as_bool()), (Some(label), Some(true)), "{at}: {v}");
    }
    let real = real_path(&project.join("m/..")).expect("there");
    assert!(real.is_absolute() && !real.to_string_lossy().contains("?") && real.ends_with("ws"), "{}", real.display());
}

#[test]
fn a_build_that_fails_is_an_error_and_gradle_runs_only_what_bazel_has_no_tests_for() {
    let d = dir("bazel-fails");
    let mut h = host(&d);
    let project = bazel_project(&mut h, &d, "echo 'ERROR: it does not compile'", 1);
    let p = json!({"project": project, "module": "m", "backend": "stock"});
    let e = call(&h, p.clone()).expect_err("no build");
    assert!(e.contains("couldn't build or run //m:tests") && e.contains("does not compile"), "{e}");
    // No `tests` target, or no Bazel, or a Gradle task named: the module's Gradle build, as before.
    let gradle = gradle_project(&d, "exit 1");
    executable(&project.join("gradlew"), &std::fs::read_to_string(gradle.join("gradlew")).expect("gradlew"));
    let asked = |p: &Value| call(&h, p.clone()).expect("gradle runs");
    let mut with_task = p.clone();
    with_task["task"] = json!("test");
    assert!(asked(&with_task)["gradle"].is_object());
    std::fs::write(d.join("no-target"), "").expect("file");
    let v = asked(&p);
    assert!(v["gradle"].is_object() && v["notes"][0].as_str().is_some_and(|n| n.contains("no //m:tests")), "{v}");
}

#[test]
fn a_class_with_no_robolectric_in_it_is_left_to_host_art() {
    let d = dir("bazel-plain");
    let mut h = host(&d);
    let project = bazel_project(&mut h, &d, "", 0);
    let req = |p: Value| Request::parse(&p).expect("parses");
    let robolectric = |r: &Request| Ctx { host: &h, req: r, stock_can: true }.leave_robolectric_to_bazel();
    assert!(robolectric(&req(json!({"project": project, "module": "m"}))).is_err());
    assert!(robolectric(&req(json!({"project": project, "module": "m", "filter": "fx.ATest#t"}))).is_err());
    assert!(robolectric(&req(json!({"project": project, "module": "m", "filter": "fx.PlainTest"}))).is_ok());
}

/// A Bazel workspace under a directory with a space, whose module `m` has plain tests, a `gradlew` that
/// says it ran, and a `bazel` whose `build` is `build` ($E is the events file, $J where the jars are).
fn dex_project(h: &mut Host, root: &Path, build: &str) -> PathBuf {
    let ws = root.join("a b");
    let project = bazel_project(h, &ws, "", 0);
    std::fs::remove_file(project.join("m/src/test/kotlin/ATest.kt")).expect("the Robolectric test");
    executable(&project.join("gradlew"), &format!("#!/bin/sh\ntouch '{}/gradle-ran'\nexit 1\n", root.display()));
    let jars = ws.join("out");
    std::fs::create_dir_all(&jars).expect("dirs");
    for (name, refused) in [
        ("tests", r#"[{"class":"fx.OddTest","reason":"a,b","test":true}]"#),
        ("project", r#"[{"class":"fx.Odd","reason":"c,d","test":false}]"#),
        ("libraries", "[]"),
    ] {
        let zip = emu_sdk::testing::stored_zip(&[("classes.dex", &empty_dex()), (host_test::REJECTED_ENTRY, refused.as_bytes())]);
        std::fs::write(jars.join(format!("{name}.jar")), zip).expect("jar");
    }
    let (test_bazel, bazel) = (h.bazel.take().expect("a fake"), ws.join("bazel-dex"));
    executable(
        &bazel,
        &format!(
            r#"#!/bin/sh
echo "$PWD $@" >> '{0}/args'
[ "$1" = build ] || exec '{1}' "$@"
for a; do case $a in --build_event_json_file=*) E=${{a#*=}};; esac; done
J='{2}'
{build}
"#,
            root.display(),
            test_bazel.display(),
            jars.display()
        ),
    );
    h.bazel = Some(bazel);
    project
}

/// A `build` that names the three jars, the last first.
const DEXED: &str = r#"for n in libraries project tests; do
echo "{\"id\":{\"namedSet\":{\"id\":\"$n\"}},\"namedSetOfFiles\":{\"files\":[{\"name\":\"m/tests_dex/$n.jar\",\"uri\":\"file://$(echo "$J" | sed 's/ /%20/g')/$n.jar\"}]}}" >> "$E"
done"#;

#[test]
fn a_bazel_module_is_dexed_by_bazel_and_gradle_never_starts() {
    let d = dir("dex-bazel");
    // Host ART's classpath, as the runtime is given it.
    installed_runtime(&d, FOUR);
    let bin = d.join("sdk/simee/host-art").join(LINUX.release).join("bin/dalvikvm64");
    let script = std::fs::read_to_string(&bin).expect("fake").replacen(
        "while ",
        &format!("for a; do case $a in *dex/tests.jar:*) echo \"$a\" > '{}/cp';; esac; done\nwhile ", d.display()),
        1,
    );
    executable(&bin, &script);
    let mut h = host(&d);
    // Nothing the Gradle way needs is there.
    h.python = Some(d.join("no-python"));
    let project = dex_project(&mut h, &d, DEXED);
    let v = call(&h, json!({"project": project, "module": "m", "backend": "native"})).expect("runs");
    assert_eq!((v["prepared_with"].as_str(), v["tests"].as_u64()), (Some("bazel"), Some(5)), "{v}");
    assert!(v["prepare_ms"].is_u64(), "{v}");
    assert_eq!(v["results"][4]["class"], "fx.OddTest", "{v}");
    assert!(v["notes"].to_string().contains("fx.Odd"), "what D8 refused of the module's own code: {v}");
    assert!(!d.join("gradle-ran").exists());
    let args = std::fs::read_to_string(d.join("args")).expect("args");
    assert!(
        args.lines().count() == 1 && args.contains("/a b/ws build --config=android") && args.trim_end().ends_with(" //m:tests_dex"),
        "{args}"
    );
    // The call's own copies, the tests first.
    let cp = std::fs::read_to_string(d.join("cp")).expect("classpath");
    let at = |name: &str| cp.find(&format!("dex/{name}.jar")).unwrap_or_else(|| panic!("no {name} in {cp}"));
    assert!(at("tests") < at("project") && at("project") < at("libraries"), "{cp}");
    assert!(!cp.contains("a b/out"), "{cp}");
}

#[test]
fn a_dex_build_that_fails_is_an_error_whatever_an_earlier_one_left_and_never_gradles() {
    for (name, build, needle) in [
        ("fails", format!("{DEXED}\necho 'ERROR: it does not compile'; exit 1"), "does not compile"),
        ("silent", "exit 0".to_owned(), "named no tests.jar"),
        (
            "no-dex",
            "echo \"ERROR: no such target '//m:tests_dex': target 'tests_dex' not declared\"; exit 1".to_owned(),
            "has //m:tests and no //m:tests_dex",
        ),
    ] {
        let d = dir(&format!("dex-{name}"));
        installed_runtime(&d, FOUR);
        let mut h = host(&d);
        let project = dex_project(&mut h, &d, &build);
        let e = call(&h, json!({"project": project, "module": "m", "backend": "native"})).expect_err(name);
        assert!(e.contains(needle), "{name}: {e}");
        // `auto` asks Bazel to run them on the JVM, which says what is wrong if that is the build.
        let v = call(&h, json!({"project": project, "module": "m"})).expect("bazel test");
        assert!(v["bazel"].is_object() && v["fallback_reason"].as_str().is_some_and(|r| r.contains(needle)), "{name}: {v}");
        assert!(!d.join("gradle-ran").exists(), "{name}");
    }
}

#[test]
fn a_package_with_no_tests_target_is_dexed_from_gradles_build_and_says_so() {
    let d = dir("dex-gradle");
    installed_runtime(&d, FOUR);
    let mut h = host(&d);
    let project = dex_project(&mut h, &d, "echo \"ERROR: no such target '//m:tests_dex'\"; exit 1");
    std::fs::write(d.join("a b/no-target"), "").expect("file");
    preparing(&mut h, &d, &tests_jar(&d, &empty_dex(), "[]"));
    let v = call(&h, json!({"project": project, "module": "m", "backend": "native"})).expect("runs");
    assert_eq!(v["prepared_with"], "gradle", "{v}");
    assert!(v["notes"].to_string().contains("Gradle built the tests: the project's Bazel build has no //m:tests"), "{v}");
}

#[test]
fn a_gradle_failure_says_why_bazel_was_not_used() {
    let why = "//m is Bazel's too, but neither bazel nor bazelisk is on the PATH";
    let e = after_bazel("test-dex: gradle failed: no build here".into(), Some(why));
    assert!(e.starts_with("test-dex: gradle failed") && e.contains("neither bazel nor bazelisk"), "{e}");
    assert_eq!(after_bazel("boom".into(), None), "boom");
}

/// Nobody else can have made it before, or read what is in it.
#[test]
fn a_work_folder_is_new_and_this_users_alone() {
    let root = dir("work");
    let (a, b) = (WorkDir::new(&root.join("made")).expect("one"), WorkDir::new(&root.join("made")).expect("another"));
    assert_ne!(a.0, b.0);
    assert!(WorkDir::is_of(&a.0, std::process::id()) && !WorkDir::is_of(&a.0, 1));
    let part = a.0.to_string_lossy().rsplit('-').next().map(str::len);
    assert_eq!(part, Some(16), "a random part: {}", a.0.display());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(std::fs::metadata(&a.0).expect("it").permissions().mode() & 0o777, 0o700);
        std::os::unix::fs::symlink(&*root, root.join("link")).expect("a link");
        assert!(WorkDir::at(root.join("link")).is_err());
    }
    let there = root.join("there");
    std::fs::create_dir(&there).expect("a folder");
    assert!(WorkDir::at(there.clone()).is_err() && there.is_dir());
}
