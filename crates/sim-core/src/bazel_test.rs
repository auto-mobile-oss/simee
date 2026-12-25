//! `host_test`'s path through a project's Bazel build (#4692): the `bazel test` command line of a
//! module's `:tests` target, the build events that say what each shard did and where its files are,
//! and which of a module's tests need Robolectric. Pure: `sim-api` runs the command and reads the
//! files. For host ART it is the `bazel build` of the module's `:tests_dex` target and the jars it made (#4732).
//!
//! A module's tests run on the JVM and with the classpath, SDK jars and working directory its Bazel
//! target gives them. A target whose runner leaves [`RESULTS`] in its undeclared outputs
//! (`bazel/android/testing/ModuleTestRunner.kt`) answers in [`crate::host_test`]'s records; any
//! other one in Bazel's JUnit XML.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::host_test::{self, Ending};

/// The records file a test's runner writes, one per shard.
pub const RESULTS: &str = "simee-results.jsonl";

/// Files that say a directory is the root of a Bazel workspace, and that it is a package.
pub const WORKSPACE_FILES: [&str; 3] = ["MODULE.bazel", "WORKSPACE.bazel", "WORKSPACE"];
pub const PACKAGE_FILES: [&str; 2] = ["BUILD.bazel", "BUILD"];

/// The `:tests` target of the package at `dir`, a directory of the workspace at `root`.
pub fn label(root: &Path, dir: &Path) -> Option<String> {
    let parts: Option<Vec<&str>> = dir.strip_prefix(root).ok()?.iter().map(|c| c.to_str()).collect();
    Some(format!("//{}:tests", parts?.join("/")))
}

/// The options every command on this workspace takes: `--config=android` when its `.bazelrc` defines
/// that configuration, which a project keeps its Android SDK behind.
pub fn config(bazelrc: &str) -> Option<&'static str> {
    let defines = |line: &str| line.split_whitespace().next().and_then(|w| w.split_once(':')).is_some_and(|(_, name)| name == "android");
    bazelrc.lines().any(defines).then_some("--config=android")
}

/// `filter` as `--test_filter`: a regular expression over `package.Class#method`. A class brings the
/// classes nested in it.
pub fn test_filter(filter: &str) -> String {
    let regex = |glob: &str| {
        let mut out = String::new();
        for c in glob.chars() {
            match c {
                '*' => out.push_str(".*"),
                c if c.is_alphanumeric() || c == '_' => out.push(c),
                c => out.extend(['\\', c]),
            }
        }
        out
    };
    let (class, method) = host_test::split_filter(filter);
    let method = method.map(|m| format!("{}$", regex(m))).unwrap_or_default();
    format!("^{}(\\$.*)?#{method}", regex(class))
}

/// The arguments of one run: never answered from the cache, each shard under its own deadline, and
/// the build events written to `events` with the paths of the files on this machine.
pub fn args(label: &str, config: Option<&str>, filter: Option<&str>, timeout_s: u64, jobs: Option<usize>, events: &Path) -> Vec<String> {
    let mut a = vec!["test".to_owned()];
    a.extend(config.map(str::to_owned));
    a.extend(["--nocache_test_results", "--test_output=summary", "--color=no", "--curses=no", "--noshow_progress"].map(str::to_owned));
    a.push(format!("--test_timeout={timeout_s}"));
    a.push("--nobuild_event_json_file_path_conversion".into());
    a.push(format!("--build_event_json_file={}", events.display()));
    match jobs {
        None => {}
        Some(1) => a.push("--test_sharding_strategy=disabled".into()),
        Some(n) => a.push(format!("--test_sharding_strategy=forced={n}")),
    }
    a.extend(filter.map(|f| format!("--test_filter={}", test_filter(f))));
    a.push(label.to_owned());
    a
}

/// What [`dex_args`] builds, in the order host ART's classpath takes them: the test classes, the
/// workspace's own code and the libraries (`bazel/android/testing/host_art_dex.bzl`).
pub const DEX_JARS: [&str; 3] = ["tests.jar", "project.jar", "libraries.jar"];

/// The target that makes the tests of `label` into dex: `//m:tests_dex` beside `//m:tests`.
pub fn dex_label(label: &str) -> String {
    format!("{label}_dex")
}

/// The arguments that build `label`, its files on this machine whatever the workspace says of a remote
/// cache, with the build events that name them written to `events`.
pub fn dex_args(label: &str, config: Option<&str>, events: &Path) -> Vec<String> {
    let mut a = vec!["build".to_owned()];
    a.extend(config.map(str::to_owned));
    a.extend(["--remote_download_outputs=toplevel", "--color=no", "--curses=no", "--noshow_progress"].map(str::to_owned));
    a.push("--nobuild_event_json_file_path_conversion".into());
    a.push(format!("--build_event_json_file={}", events.display()));
    a.push(label.to_owned());
    a
}

/// The [`DEX_JARS`] a build of `label` made, from its events; an error names one that isn't there.
pub fn dex_jars(events: &str, label: &str) -> Result<Vec<PathBuf>, String> {
    let files = built_files(events);
    let find = |name: &&str| {
        let found = files.iter().find(|f| f.file_name().is_some_and(|n| n == *name));
        found.cloned().ok_or_else(|| format!("Bazel built {label} and named no {name} on this machine"))
    };
    DEX_JARS.iter().map(find).collect()
}

/// The query for the tests `label` stands for, a `test_suite`'s included, as XML [`test_runs`] reads.
pub fn query(label: &str) -> [String; 2] {
    ["--output=xml".to_owned(), format!("tests({label})")]
}

/// How many test processes a run may start: each target's shards (`jobs` forces that many), three
/// times over for one its BUILD file calls flaky, which Bazel tries again.
pub fn test_runs(query_xml: &str, jobs: Option<usize>) -> usize {
    let count = |rule: &str| {
        let value = |name: &str| rule.split_once(&format!("name=\"{name}\" value=\""))?.1.split('"').next();
        let shards = value("shard_count").and_then(|v| v.parse::<usize>().ok()).unwrap_or(1).max(1);
        jobs.unwrap_or(shards).max(1) * if value("flaky") == Some("true") { 3 } else { 1 }
    };
    query_xml.split("<rule ").skip(1).map(count).sum::<usize>().max(1)
}

/// When a run is given up on though Bazel hasn't: `timeout` for the build, then `timeout` for each of
/// `runs` test processes, since Bazel may run them one after another, with the 15 s it gives one to end.
pub fn deadline(timeout: Duration, runs: usize) -> Duration {
    let each = timeout.saturating_add(Duration::from_secs(15));
    timeout.saturating_add(each.saturating_mul(u32::try_from(runs).unwrap_or(u32::MAX))).saturating_add(Duration::from_secs(60))
}

/// What one shard's test process did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shard {
    /// The target it is of: a `:tests` that is a `test_suite` has several.
    pub label: String,
    /// Bazel's word for it: `PASSED`, `FAILED`, `TIMEOUT`.
    pub status: String,
    pub exit_code: i32,
    pub duration_ms: u64,
    /// Its files by the name Bazel gives them: `test.log`, `test.xml`, `test.outputs/<name>`.
    pub files: BTreeMap<String, PathBuf>,
}

impl Shard {
    /// How the process ended. `tests_failed` says its results reached their end with a bad test in
    /// them, and only then is a failure its tests': else the process failed for a reason they don't
    /// give. A shell's `128 + n` is a process that died of signal `n`.
    pub fn ending(&self, tests_failed: bool, timeout_s: u64) -> Ending {
        match self.status.as_str() {
            "TIMEOUT" => Ending::TimedOut { secs: timeout_s },
            _ if tests_failed || self.status == "PASSED" => Ending::Completed,
            _ if (129..=192).contains(&self.exit_code) => Ending::Crashed { signal: self.exit_code - 128 },
            _ => Ending::Exited { code: self.exit_code },
        }
    }
}

/// The shards of a run in order, from its build events; the last attempt of one Bazel tried again.
/// A line that isn't an event is passed over: a command that was killed leaves a torn one.
pub fn shards(events: &str) -> Vec<Shard> {
    let mut out = BTreeMap::new();
    for e in events.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
        let (id, r) = (&e["id"]["testResult"], &e["testResult"]);
        let Some(status) = r["status"].as_str() else { continue };
        let files = r["testActionOutput"].as_array().into_iter().flatten();
        let files = files.filter_map(|f| Some((f["name"].as_str()?.to_owned(), file_path(f["uri"].as_str()?, cfg!(windows))?)));
        let label = id["label"].as_str().unwrap_or_default().to_owned();
        let shard = Shard {
            label: label.clone(),
            status: status.to_owned(),
            exit_code: r["executionInfo"]["exitCode"].as_i64().and_then(|c| i32::try_from(c).ok()).unwrap_or(0),
            // Protobuf's JSON writes a 64-bit number as a string.
            duration_ms: r["testAttemptDurationMillis"].as_str().and_then(|ms| ms.parse().ok()).unwrap_or(0),
            files: files.collect(),
        };
        out.insert((label, id["run"].as_u64(), id["shard"].as_u64()), shard);
    }
    out.into_values().collect()
}

/// The files on this machine that a build's events name.
pub fn built_files(events: &str) -> Vec<PathBuf> {
    let events = events.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok());
    let sets = events.filter_map(|mut e| Some(e["namedSetOfFiles"]["files"].as_array_mut()?.split_off(0)));
    sets.flatten().filter_map(|f| file_path(f["uri"].as_str()?, cfg!(windows))).collect()
}

/// The path of a `file://` URL.
fn file_path(url: &str, windows: bool) -> Option<PathBuf> {
    let path = url.strip_prefix("file://")?;
    // `file:///C:/x` on Windows.
    let path = if windows { path.trim_start_matches('/') } else { path };
    let mut bytes = Vec::new();
    let mut rest = path.as_bytes();
    while let [first, tail @ ..] = rest {
        let hex = tail.get(..2).filter(|_| *first == b'%').and_then(|h| std::str::from_utf8(h).ok());
        if let Some(b) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            bytes.push(b);
            rest = &tail[2..];
        } else {
            bytes.push(*first);
            rest = tail;
        }
    }
    String::from_utf8(bytes).ok().map(PathBuf::from)
}

/// The test classes `filter` selects that Robolectric runs, as a module's Kotlin and Java test
/// sources say it: declared in a file that names Robolectric or `AndroidJUnit4`, or in one that
/// extends a class of such a file. A file's other classes count too, so this can name too many.
pub fn robolectric_classes(sources: &[String], filter: Option<&str>) -> Vec<String> {
    let mut needs: Vec<bool> = sources.iter().map(|s| s.contains("org.robolectric") || s.contains("AndroidJUnit4")).collect();
    loop {
        let bases: Vec<&str> = sources.iter().zip(&needs).filter(|(_, n)| **n).flat_map(|(s, _)| class_names(s)).collect();
        let extends = |s: &String| bases.iter().any(|b| s.contains(&format!(": {b}(")) || s.contains(&format!("extends {b} ")));
        let more: Vec<bool> = sources.iter().zip(&needs).map(|(s, n)| *n || extends(s)).collect();
        if more == needs {
            break;
        }
        needs = more;
    }
    let mut found = Vec::new();
    for source in sources.iter().zip(&needs).filter(|(_, n)| **n).map(|(s, _)| s) {
        let package = source.lines().find_map(|l| l.strip_prefix("package ")).map(|p| p.trim().trim_end_matches(';'));
        let qualified = |c: &str| package.map_or_else(|| c.to_owned(), |p| format!("{p}.{c}"));
        found.extend(class_names(source).into_iter().map(qualified).filter(|c| host_test::selects_class(filter, c)));
    }
    found.sort();
    found.dedup();
    found
}

/// The top-level classes a source declares: `class Name` on a line that isn't indented.
fn class_names(source: &str) -> Vec<&str> {
    let top_level = source.lines().filter(|l| !l.starts_with([' ', '\t', '*', '/']));
    top_level.filter_map(|l| l.split([' ', '(', '<', ':', '{']).skip_while(|w| *w != "class").nth(1).filter(|w| !w.is_empty())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_module_directory_is_its_packages_tests_target() {
        let root = Path::new("/w");
        assert_eq!(label(root, Path::new("/w/ondevice/android/protocol")).as_deref(), Some("//ondevice/android/protocol:tests"));
        assert_eq!(label(root, root).as_deref(), Some("//:tests"));
        assert_eq!(label(root, Path::new("/elsewhere")), None);
    }

    #[test]
    fn the_android_configuration_is_asked_for_only_where_it_is_defined() {
        assert_eq!(config("build --x\ncommon:android --repo_env=A=1\n"), Some("--config=android"));
        assert_eq!(config("build --x\n# common:android\nbuild:androidx --y\n"), None);
    }

    #[test]
    fn a_filter_is_an_anchored_regular_expression_over_class_and_method() {
        assert_eq!(test_filter("a.B"), r"^a\.B(\$.*)?#");
        assert_eq!(test_filter("a.B#adds*"), r"^a\.B(\$.*)?#adds.*$");
        assert_eq!(test_filter("a.*"), r"^a\..*(\$.*)?#");
        assert_eq!(test_filter("a.B$C#m-1"), r"^a\.B\$C(\$.*)?#m\-1$");
    }

    #[test]
    fn a_run_says_its_deadline_its_shards_and_its_filter_with_the_target_last() {
        let e = Path::new("/t/events.json");
        let a = args("//m:tests", Some("--config=android"), Some("a.B"), 30, Some(4), e);
        assert_eq!((a[0].as_str(), a[1].as_str(), a.last().map(String::as_str)), ("test", "--config=android", Some("//m:tests")));
        for want in [
            "--nocache_test_results",
            "--test_timeout=30",
            "--build_event_json_file=/t/events.json",
            "--test_sharding_strategy=forced=4",
            r"--test_filter=^a\.B(\$.*)?#",
        ] {
            assert!(a.iter().any(|x| x == want), "{want}: {a:?}");
        }
        assert!(args("//m:tests", None, None, 30, Some(1), e).contains(&"--test_sharding_strategy=disabled".to_owned()));
        let own = args("//m:tests", None, None, 30, None, e);
        assert!(
            !own.iter().any(|x| x.contains("sharding") || x.contains("filter") || x.contains("config")),
            "the target's own shards: {own:?}"
        );
    }

    /// Events as Bazel 9.3.3 writes them, cut to the fields read.
    const EVENTS: &str = r#"{"id":{"started":{}},"started":{"uuid":"x"}}
{"id":{"testResult":{"label":"//m:tests","run":1,"shard":2,"attempt":1}},"testResult":{"testActionOutput":[{"name":"test.log","uri":"file:///o/s2/test.log"}],"testAttemptDurationMillis":"5037","status":"TIMEOUT","executionInfo":{"strategy":"darwin-sandbox","exitCode":142}}}
{"id":{"testResult":{"label":"//m:tests","run":1,"shard":1,"attempt":1}},"testResult":{"testActionOutput":[],"testAttemptDurationMillis":"3","status":"FAILED","executionInfo":{"exitCode":134}}}
{"id":{"testResult":{"label":"//m:tests","run":1,"shard":1,"attempt":2}},"testResult":{"testActionOutput":[{"name":"test.log","uri":"file:///o/a%20b/test.log"},{"name":"test.outputs/simee-results.jsonl","uri":"file:///o/r.jsonl"},{"name":"test.xml","uri":"bytestream://cache/blobs/1"}],"testAttemptDurationMillis":"947","status":"FAILED","executionInfo":{"exitCode":1}}}
{"id":{"testSu"#;

    #[test]
    fn events_give_each_shards_last_attempt_and_its_files() {
        let s = shards(EVENTS);
        assert_eq!(s.iter().map(|s| (s.status.as_str(), s.duration_ms)).collect::<Vec<_>>(), [("FAILED", 947), ("TIMEOUT", 5037)]);
        assert!(s[0].files["test.outputs/simee-results.jsonl"].ends_with("o/r.jsonl"));
        assert!(!s[0].files.contains_key("test.xml"), "a file that isn't on this machine isn't named");
        assert_eq!(file_path("file:///o/a%20b/test.log", false), Some(PathBuf::from("/o/a b/test.log")));
        assert_eq!(file_path("file:///C:/o/t%", true), Some(PathBuf::from("C:/o/t%")));
    }

    #[test]
    fn a_dex_builds_jars_come_from_its_events_in_classpath_order() {
        assert_eq!(dex_label("//m:tests"), "//m:tests_dex");
        let a = dex_args("//m:tests_dex", Some("--config=android"), Path::new("/t t/e.json"));
        assert_eq!((a[0].as_str(), a[1].as_str(), a.last().map(String::as_str)), ("build", "--config=android", Some("//m:tests_dex")));
        assert!(a.contains(&"--build_event_json_file=/t t/e.json".to_owned()), "{a:?}");
        // A Windows host's file URLs name a drive (`file:///C:/x`).
        let drive = if cfg!(windows) { "C:/" } else { "" };
        let events = |scheme: &str| {
            format!(
                r#"{{"id":{{"started":{{}}}},"started":{{"uuid":"x"}}}}
{{"id":{{"namedSet":{{"id":"0"}}}},"namedSetOfFiles":{{"files":[{{"name":"m/tests_dex/libraries.jar","uri":"file:///{drive}o%20o/libraries.jar"}},{{"name":"m/tests_dex/tests.jar","uri":"{scheme}:///{drive}o%20o/tests.jar"}}]}}}}
{{"id":{{"namedSet":{{"id":"1"}}}},"namedSetOfFiles":{{"files":[{{"name":"m/tests_dex/project.jar","uri":"file:///{drive}o%20o/project.jar"}}]}}}}
{{"id":{{"targetComp"#
            )
        };
        let jars = dex_jars(&events("file"), "//m:tests_dex").expect("all three");
        let root = if cfg!(windows) { "C:/o o" } else { "/o o" };
        assert_eq!(jars, ["tests.jar", "project.jar", "libraries.jar"].map(|j| PathBuf::from(format!("{root}/{j}"))));
        let e = dex_jars(&events("bytestream"), "//m:tests_dex").expect_err("one is remote");
        assert!(e.contains("//m:tests_dex") && e.contains("no tests.jar"), "{e}");
    }

    #[test]
    fn a_suites_targets_keep_their_shards_apart() {
        let event = |label: &str, status: &str| {
            format!(r#"{{"id":{{"testResult":{{"label":"{label}","run":1,"shard":1,"attempt":1}}}},"testResult":{{"status":"{status}"}}}}"#)
        };
        let s = shards(&[event("//m:a", "FAILED"), event("//m:b", "PASSED")].join("\n"));
        assert_eq!(s.iter().map(|s| (s.label.as_str(), s.status.as_str())).collect::<Vec<_>>(), [("//m:a", "FAILED"), ("//m:b", "PASSED")]);
    }

    #[test]
    fn the_deadline_leaves_time_for_every_shard_that_may_queue() {
        // As `bazel query --output=xml` writes them, cut: a plain target, a sharded one, a flaky one.
        let xml = r#"<query version="2"><rule class="sh_test" name="//m:a"><string name="size" value="medium"/></rule>
<rule class="sh_test" name="//m:b"><int name="shard_count" value="4"/></rule>
<rule class="sh_test" name="//m:c"><boolean name="flaky" value="true"/><int name="shard_count" value="2"/></rule></query>"#;
        assert_eq!((test_runs(xml, None), test_runs(xml, Some(8)), test_runs(xml, Some(1))), (11, 40, 5));
        assert_eq!((test_runs("", None), test_runs("", Some(3))), (1, 1));
        let minute = Duration::from_secs(60);
        assert_eq!(deadline(minute, 1).as_secs(), 60 + 75 + 60);
        assert_eq!(deadline(minute, 8).as_secs(), 60 + 8 * 75 + 60);
    }

    #[test]
    fn a_shard_ends_as_its_status_and_exit_code_say() {
        let shard = |status: &str, exit_code| Shard {
            label: String::new(),
            status: status.into(),
            exit_code,
            duration_ms: 0,
            files: BTreeMap::new(),
        };
        assert_eq!(shard("PASSED", 0).ending(true, 9), Ending::Completed);
        assert_eq!(shard("FAILED", 1).ending(true, 9), Ending::Completed, "its tests failed");
        assert_eq!(shard("FAILED", 1).ending(false, 9), Ending::Exited { code: 1 });
        assert_eq!(shard("FAILED", 0).ending(false, 9), Ending::Exited { code: 0 }, "a test called System.exit(0)");
        assert_eq!(shard("FAILED", 134).ending(false, 9), Ending::Crashed { signal: 6 });
        assert_eq!(shard("TIMEOUT", 142).ending(false, 9), Ending::TimedOut { secs: 9 });
    }

    #[test]
    fn robolectric_classes_are_read_from_the_sources_with_what_extends_them() {
        let sources = [
            "package a.b\n\nimport org.robolectric.RobolectricTestRunner\n\n@RunWith(RobolectricTestRunner::class)\nabstract class Base(val x: Int) {\n  class Inner\n}\n",
            "package a.b\n\nclass ChildTest : Base(1) {\n}\n",
            "package a.c;\n\npublic final class JavaTest extends ChildTest {\n}\n",
            "package a.b\n\n/** class of its own */\nclass PlainTest {\n}\n",
            "package a.d\n\n@RunWith(AndroidJUnit4::class) class OneLineTest\n",
        ]
        .map(str::to_owned);
        assert_eq!(robolectric_classes(&sources, None), ["a.b.Base", "a.b.ChildTest", "a.c.JavaTest", "a.d.OneLineTest"]);
        assert_eq!(robolectric_classes(&sources, Some("a.b.ChildTest#m")), ["a.b.ChildTest"]);
        assert!(robolectric_classes(&sources, Some("a.b.PlainTest")).is_empty());
        assert!(robolectric_classes(&[], None).is_empty());
    }
}
