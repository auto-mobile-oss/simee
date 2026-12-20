//! The stock path of `host_test` (#4486): a project's Gradle unit test task, as a command line and
//! the report directory it writes. Pure: `sim-api` runs it and reads the reports with
//! [`junit_xml`](crate::junit_xml).
//!
//! The task is the one a module's plugins define: `test` for a JVM module and `testDebugUnitTest`
//! for an Android library or application. Its result cache is turned off the way `gradle clean<Task>`
//! does (the task reruns whatever its inputs), and the build cache is not consulted, so a run
//! measures the tests and not a replay.

use std::path::PathBuf;

/// The unit test task of a module whose build file reads `build_file`: `testDebugUnitTest` when it
/// applies an Android plugin (`com.android.`, `automobile.android-`, `android-library`,
/// `android-application`, `android {`), else `test`.
pub fn default_task(build_file: &str) -> &'static str {
    let android = [
        "com.android.",
        "automobile.android-",
        "android-library",
        "android-application",
        "androidApplication",
        "androidLibrary",
        "android {",
    ]
    .iter()
    .any(|marker| build_file.contains(marker));
    if android { "testDebugUnitTest" } else { "test" }
}

/// A module's path (`:playground:demos`, `playground:demos`, `protocol`) as Gradle writes it
/// before a task name: leading `:` and segments, no empty segment, no path separators.
pub fn module_path(module: &str) -> Result<String, String> {
    let trimmed = module.trim_matches(':');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let ok = trimmed
        .split(':')
        .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) && s != "." && s != "..");
    if !ok {
        return Err(format!(
            "module `{module}` isn't a Gradle project path: segments of letters, digits, `-`, `_` and `.` joined by `:` (`:playground:demos`)"
        ));
    }
    Ok(format!(":{trimmed}"))
}

/// The module's directory under the project: `:a:b` is `a/b`; the root project is empty.
pub fn module_dir(module: &str) -> PathBuf {
    module.trim_matches(':').split(':').filter(|s| !s.is_empty()).collect()
}

/// A task name Gradle accepts after a module path: letters and digits only.
pub fn check_task(task: &str) -> Result<(), String> {
    if !task.is_empty() && task.bytes().all(|b| b.is_ascii_alphanumeric()) {
        Ok(())
    } else {
        Err(format!("task `{task}` isn't a Gradle task name (letters and digits, as `test` or `testDebugUnitTest`)"))
    }
}

/// `filter` (`Class`, `Class#method`, `pkg.*`) as the pattern of Gradle's `--tests`.
pub fn tests_pattern(filter: &str) -> String {
    filter.replacen('#', ".", 1)
}

/// The arguments for one run: the task cleaned (so its result cache can't answer) and run, the
/// build cache off, plain output and the filter as `--tests`.
pub fn args(module: &str, task: &str, filter: Option<&str>) -> Result<Vec<String>, String> {
    check_task(task)?;
    let path = module_path(module)?;
    let clean = format!("{path}:clean{}{}", task[..1].to_uppercase(), &task[1..]);
    let mut a = vec!["--console=plain".to_owned(), "--no-build-cache".to_owned(), clean, format!("{path}:{task}")];
    if let Some(f) = filter {
        a.push("--tests".into());
        a.push(tests_pattern(f));
    }
    Ok(a)
}

/// Where the task writes its JUnit XML reports, relative to the project: `<module dir>/build/test-results/<task>`.
pub fn results_dir(module: &str, task: &str) -> PathBuf {
    module_dir(module).join("build/test-results").join(task)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_modules_run_the_debug_unit_test_task_and_jvm_modules_test() {
        assert_eq!(default_task("plugins { id(\"automobile.android-library\") }"), "testDebugUnitTest");
        assert_eq!(default_task("plugins { id(\"com.android.application\") }"), "testDebugUnitTest");
        assert_eq!(default_task("plugins { alias(libs.plugins.android.library) }\nandroid {"), "testDebugUnitTest");
        assert_eq!(default_task("plugins { id(\"automobile.kotlin-common\")\n kotlin(\"jvm\") }"), "test");
        assert_eq!(default_task(""), "test");
    }

    #[test]
    fn module_paths_are_normalized_and_hostile_ones_refused() {
        assert_eq!(module_path("protocol").as_deref(), Ok(":protocol"));
        assert_eq!(module_path(":playground:demos").as_deref(), Ok(":playground:demos"));
        assert_eq!(module_path("").as_deref(), Ok(""), "the root project");
        for bad in ["a/b", "../x", "a::b", "a b", "a;b", ":a:..", "$(x)"] {
            assert!(module_path(bad).is_err(), "{bad}");
        }
        assert_eq!(module_dir(":playground:demos"), PathBuf::from("playground/demos"));
        assert_eq!(module_dir(""), PathBuf::new());
    }

    #[test]
    fn the_command_cleans_the_task_and_turns_the_build_cache_off() {
        let a = args(":protocol", "test", None).expect("args");
        assert_eq!(a, ["--console=plain", "--no-build-cache", ":protocol:cleanTest", ":protocol:test"]);
        let a = args("playground:demos", "testDebugUnitTest", Some("a.B#m")).expect("args");
        assert_eq!(
            a,
            [
                "--console=plain",
                "--no-build-cache",
                ":playground:demos:cleanTestDebugUnitTest",
                ":playground:demos:testDebugUnitTest",
                "--tests",
                "a.B.m"
            ]
        );
        assert!(args(":m", "test; rm -rf /", None).is_err());
        assert_eq!(tests_pattern("a.*"), "a.*");
        assert_eq!(
            results_dir(":playground:demos", "testDebugUnitTest"),
            PathBuf::from("playground/demos/build/test-results/testDebugUnitTest")
        );
    }
}
