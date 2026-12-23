//! A Gradle module's unit tests as the dex host ART runs (#4486): `prepare/test-dex.py`, carried in
//! the binary, run with `python3`. It has Gradle build the test classes and print the classpath the
//! test task uses, and D8 dex both, into the two files [`crate::run::Job`] takes. D8 is slow over a
//! module's libraries, so their dex is kept in a cache by content.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use sim_core::host_test::Ending;

use crate::{Error, Result, launch};

/// The script, also run from a checkout as `scripts/host-art/test-dex.py`.
const SCRIPT: &str = include_str!("../prepare/test-dex.py");
/// How much of its output an error can quote.
const OUTPUT_KEPT: usize = 16 << 10;

/// What to prepare.
pub struct Prep<'a> {
    /// `python3`; [`find_python`] on a real host.
    pub python: &'a Path,
    pub project: &'a Path,
    /// `:playground:demos`.
    pub module: &'a str,
    /// The unit test task whose classes and classpath are used.
    pub task: &'a str,
    pub api: u32,
    /// The Android SDK that has D8 and the platform's `android.jar`.
    pub sdk_root: &'a Path,
    /// Where the libraries' dex is kept between runs.
    pub cache: &'a Path,
    /// The directory the two files go in; made if missing.
    pub out: &'a Path,
    pub timeout: Duration,
    pub on_start: &'a (dyn Fn(u32) + Sync),
    pub canceled: &'a (dyn Fn() -> bool + Sync),
}

/// The files made.
#[derive(Debug)]
pub struct Prepared {
    pub tests: PathBuf,
    pub classpath: PathBuf,
    pub elapsed: Duration,
}

/// The host's `python3`, or what to install.
pub fn find_python() -> Result<PathBuf> {
    sim_core::exe::find("python3").ok_or_else(|| {
        Error::Setup("no python3 on the PATH, which making the tests' dex needs: install it, or give `tests` and `classpath`".into())
    })
}

/// Builds and dexes the module's tests.
pub fn run(prep: &Prep<'_>) -> Result<Prepared> {
    std::fs::create_dir_all(prep.out).map_err(Error::io(prep.out))?;
    let script = prep.out.join("test-dex.py");
    std::fs::write(&script, SCRIPT).map_err(Error::io(&script))?;
    let mut command = Command::new(prep.python);
    command.arg("-I").arg(&script).arg("--project").arg(prep.project).args(["--module", prep.module, "--task", prep.task]);
    command.args(["--api", &prep.api.to_string()]).arg("--cache").arg(prep.cache).arg("--out").arg(prep.out);
    command.env("ANDROID_HOME", prep.sdk_root).current_dir(prep.project);
    let seen = launch::supervise(&mut command, launch::Leftovers::Keep, prep.timeout, OUTPUT_KEPT, prep.on_start, prep.canceled)?;
    let what = format!("making the dex of {}'s tests", prep.module);
    match seen.ending {
        _ if seen.canceled => return Err(Error::Setup(format!("canceled: {what} was stopped"))),
        Ending::Completed => {}
        Ending::TimedOut { secs } => return Err(Error::Setup(format!("{what} hit the {secs} s timeout"))),
        Ending::Exited { .. } | Ending::Crashed { .. } => {
            return Err(Error::Setup(format!("{what} failed: {}", String::from_utf8_lossy(&seen.output).trim())));
        }
    }
    Ok(Prepared { tests: prep.out.join("tests.jar"), classpath: prep.out.join("classpath.jar"), elapsed: seen.elapsed })
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn go(body: &str) -> (Result<Prepared>, sim_core::scratch::Scratch) {
        let dir = sim_core::scratch::Scratch::new("emu-hostart-prepare");
        let python = dir.join("python3");
        std::fs::write(&python, format!("#!/bin/sh\n{body}\n")).expect("script");
        std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let made = run(&Prep {
            python: &python,
            project: &dir,
            module: ":a:b",
            task: "test",
            api: 35,
            sdk_root: &dir.join("sdk"),
            cache: &dir.join("cache"),
            out: &dir.join("out"),
            timeout: Duration::from_secs(20),
            on_start: &|_| {},
            canceled: &|| false,
        });
        (made, dir)
    }

    #[test]
    fn the_script_is_run_isolated_over_the_module_and_its_files_are_named() {
        let (made, dir) = go("echo \"$@\" > seen; echo $ANDROID_HOME >> seen");
        let made = made.expect("runs");
        assert_eq!((made.tests, made.classpath), (dir.join("out/tests.jar"), dir.join("out/classpath.jar")));
        let seen = std::fs::read_to_string(dir.join("seen")).expect("seen");
        assert!(seen.starts_with("-I ") && seen.contains("--module :a:b --task test --api 35 --cache"), "{seen}");
        assert!(seen.trim_end().ends_with("/sdk"), "{seen}");
        assert_eq!(std::fs::read_to_string(dir.join("out/test-dex.py")).expect("script"), SCRIPT);
    }

    #[test]
    fn a_build_that_fails_is_an_error_with_what_it_said() {
        let (made, _dir) = go("echo 'test-dex: gradle failed:' >&2; echo 'Unresolved reference: foo' >&2; exit 1");
        let e = made.expect_err("fails").to_string();
        assert!(e.contains(":a:b") && e.contains("Unresolved reference: foo"), "{e}");
    }

    #[test]
    fn parts_a_killed_run_left_are_swept_and_one_in_the_making_is_not() {
        let Ok(python) = find_python() else { return eprintln!("skipped: no python3") };
        let dir = sim_core::scratch::Scratch::new("emu-hostart-sweep");
        std::fs::write(dir.join("test_dex.py"), SCRIPT).expect("script");
        for f in [".part-1.jar", ".part-2.jar", "libraries-a.jar"] {
            std::fs::write(dir.join(f), "x").expect("file");
        }
        let old = std::time::SystemTime::now() - Duration::from_secs(48 * 3600);
        for f in [".part-1.jar", "libraries-a.jar"] {
            std::fs::File::options().write(true).open(dir.join(f)).expect("open").set_modified(old).expect("age");
        }
        let code =
            "import sys; sys.dont_write_bytecode = True; sys.path.insert(0, sys.argv[1]); import test_dex; test_dex.sweep(sys.argv[1])";
        let out = Command::new(python).args(["-I", "-c", code]).arg(&*dir).output().expect("python3");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let left = |f: &str| dir.join(f).exists();
        assert_eq!([left(".part-1.jar"), left(".part-2.jar"), left("libraries-a.jar")], [false, true, true]);
    }
}
