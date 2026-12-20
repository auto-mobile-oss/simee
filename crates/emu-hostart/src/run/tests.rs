use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicU32, Ordering};

use super::*;
use crate::runtime::tests::fake_runtime;

/// A fake `dalvikvm64`: with `--list` it names four classes; otherwise it runs the classes of
/// `--select-file`, or all four when scanning, one passing test each, except `b.DeltaTest`, which
/// does what `delta` says (shell commands run in its place).
fn runtime_with(delta: &str) -> (Runtime, sim_core::scratch::Scratch) {
    let dir = sim_core::scratch::Scratch::new("emu-hostart-run");
    fake_runtime(&dir);
    let body = format!(
        r#"#!/bin/sh
while [ $# -gt 0 ]; do
  case "$1" in
    --results) R=$2; shift ;;
    --list) LIST=1 ;;
    --select-file) SEL=$2; shift ;;
    --filter) F=$2; shift ;;
    --scan) shift ;;
  esac
  shift
done
ALL="a.AlphaTest a.BetaTest a.GammaTest b.DeltaTest"
if [ -n "$LIST" ]; then
  for c in $ALL SimeeRunner; do echo "{{\"event\":\"class\",\"name\":\"$c\"}}" >> $R; done
  echo '{{"event":"done","engines":[]}}' >> $R
  exit 0
fi
if [ -n "$SEL" ]; then NAMES=$(cat $SEL); else NAMES=$ALL; fi
for c in $NAMES; do
  echo "{{\"event\":\"started\",\"class\":\"$c\",\"test\":\"t\"}}" >> $R
  if [ "$c" = b.DeltaTest ]; then
    {delta}
  fi
  echo "{{\"event\":\"finished\",\"class\":\"$c\",\"test\":\"t\",\"status\":\"ok\",\"ms\":1}}" >> $R
done
echo '{{"event":"done","engines":["platform"]}}' >> $R
echo ran $NAMES
"#
    );
    let bin = dir.join("bin/dalvikvm64");
    std::fs::write(&bin, body).expect("script");
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    (Runtime::at(&*dir).expect("runtime"), dir)
}

fn dex(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, b"dex\n039\0padding").expect("dex");
    p
}

fn go(rt: &Runtime, dir: &Path, tests: &[PathBuf], filter: Option<&str>, jobs: usize) -> Result<Report> {
    run(&Job {
        runtime: rt,
        work: &dir.join("work"),
        tests,
        classpath: &[],
        filter,
        timeout: Duration::from_secs(20),
        jobs,
        framework: None,
        cwd: None,
        output_limit: 1 << 16,
        on_start: &|_| {},
        canceled: &|| false,
    })
}

#[test]
fn one_job_is_one_process_that_scans_for_itself() {
    let (rt, dir) = runtime_with("true");
    let r = go(&rt, &dir, &[dex(&dir, "t.dex")], None, 1).expect("runs");
    assert_eq!((r.shards, r.pids.len(), r.run.tests.len()), (1, 1, 4));
    assert!(r.run.passed());
    assert!(String::from_utf8_lossy(&r.output).contains("ran a.AlphaTest a.BetaTest a.GammaTest b.DeltaTest"));
}

#[test]
fn several_jobs_list_then_split_the_classes_and_merge_the_results() {
    let (rt, dir) = runtime_with("true");
    let pids = AtomicU32::new(0);
    let r = run(&Job {
        runtime: &rt,
        work: &dir.join("work"),
        tests: &[dex(&dir, "t.dex")],
        classpath: &[],
        filter: None,
        timeout: Duration::from_secs(20),
        jobs: 2,
        framework: None,
        cwd: None,
        output_limit: 1 << 16,
        on_start: &|_| {
            pids.fetch_add(1, Ordering::SeqCst);
        },
        canceled: &|| false,
    })
    .expect("runs");
    assert_eq!(pids.load(Ordering::SeqCst), 3, "one listing process and two shards");
    assert_eq!((r.shards, r.pids.len(), r.run.tests.len()), (2, 3, 4), "the runner's own class is left out of the list");
    assert!(r.run.passed());
    let out = String::from_utf8_lossy(&r.output);
    assert!(out.contains("--- shard 1 ---") && out.contains("ran a.AlphaTest a.GammaTest"), "{out}");
    assert!(out.contains("--- shard 2 ---") && out.contains("ran a.BetaTest b.DeltaTest"), "{out}");
}

#[test]
fn the_class_part_of_a_filter_narrows_the_listing_and_an_empty_match_says_so() {
    let (rt, dir) = runtime_with("true");
    let r = go(&rt, &dir, &[dex(&dir, "t.dex")], Some("a.*"), 2).expect("runs");
    assert_eq!(r.run.tests.len(), 3);
    assert!(r.run.tests.iter().all(|t| t.class.starts_with("a.")));
    let none = go(&rt, &dir, &[dex(&dir, "t.dex")], Some("z.*"), 2).expect("runs");
    assert_eq!((none.shards, none.run.status()), (0, "no_tests"));
    assert!(none.run.notes.iter().any(|n| n.contains("no class of the test files matches")), "{:?}", none.run.notes);
}

#[test]
fn a_shard_that_exits_early_makes_the_run_an_exit_naming_its_test() {
    let (rt, dir) = runtime_with("exit 0");
    let r = go(&rt, &dir, &[dex(&dir, "t.dex")], None, 2).expect("runs");
    assert_eq!(r.run.status(), "exit");
    assert!(!r.run.passed());
    let bad = r.run.tests.iter().find(|t| t.status.is_bad()).expect("the test in flight");
    assert_eq!((bad.class.as_str(), bad.test.as_str()), ("b.DeltaTest", "t"));
    // The other shard's tests still count.
    assert!(r.run.tests.iter().filter(|t| t.status == host_test::Status::Ok).count() >= 2);
}

#[test]
fn bad_input_is_refused_before_a_process_starts() {
    let (rt, dir) = runtime_with("true");
    let started = AtomicU32::new(0);
    let job = |tests: &[PathBuf], filter: Option<&str>| {
        run(&Job {
            runtime: &rt,
            work: &dir.join("work"),
            tests,
            classpath: &[],
            filter,
            timeout: Duration::from_secs(5),
            jobs: 1,
            framework: None,
            cwd: None,
            output_limit: 10,
            on_start: &|_| {
                started.fetch_add(1, Ordering::SeqCst);
            },
            canceled: &|| false,
        })
    };
    assert!(job(&[], None).expect_err("no tests").to_string().contains("no test files"));
    assert!(job(&[dir.join("missing.dex")], None).is_err());
    assert!(job(&[dex(&dir, "t.dex")], Some("a.B#")).expect_err("filter").to_string().contains("Class#method"));
    assert_eq!(started.load(Ordering::SeqCst), 0);
}
