//! A test run: the input files checked, the tests' classes listed and split over `jobs`
//! processes, each shard run by [`crate::launch`], and the results merged into one
//! [`sim_core::host_test::Run`].
//!
//! With one job there is one process that scans the tests' files itself. With more, one short
//! process lists the candidate classes first (the runner's `--list`: ART's own view of what is in
//! the dex, nested and synthetic classes left out), the class part of the filter narrows them,
//! [`sim_core::host_test::shard`] splits them, and the shards run side by side, each in its own
//! scratch directory with its own deadline.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use sim_core::child_wait::Pace;
use sim_core::host_art::{self, Framework};
use sim_core::host_test::{self, Run};

use crate::launch::{self, Outcome, Request};
use crate::runtime::Runtime;
use crate::{Error, Result, inputs};

/// What to run.
pub struct Job<'a> {
    pub runtime: &'a Runtime,
    /// A scratch directory for the whole run; shards use subdirectories.
    pub work: &'a Path,
    /// Dex, jar or APK files whose classes are the candidate tests.
    pub tests: &'a [PathBuf],
    /// Dex, jar or APK files the tests need (the app, its libraries, JUnit): on the classpath, not scanned.
    pub classpath: &'a [PathBuf],
    /// `Class`, `Class#method` or `pkg.*` ([`sim_core::host_test::check_filter`]).
    pub filter: Option<&'a str>,
    /// Each process's deadline.
    pub timeout: Duration,
    /// Processes to run at once (at least one).
    pub jobs: usize,
    pub framework: Option<&'a Framework>,
    pub cwd: Option<&'a Path>,
    /// The most output bytes kept per process.
    pub output_limit: usize,
    pub on_start: &'a (dyn Fn(u32) + Sync),
    pub canceled: &'a (dyn Fn() -> bool + Sync),
}

/// What a run answered with and what came along.
#[derive(Debug)]
pub struct Report {
    pub run: Run,
    /// The pid of every process started, listing included.
    pub pids: Vec<u32>,
    /// The tail of what the test processes printed, shards in order, each under a header line
    /// when there are several.
    pub output: Vec<u8>,
    pub output_truncated: bool,
    /// How many processes ran tests.
    pub shards: usize,
    pub elapsed: Duration,
    pub canceled: bool,
}

/// How many processes to share a run's classes when the caller doesn't say: the host's physical
/// cores (tests are CPU-bound, and a second thread of a core adds little), no more than this
/// process may use. [`run`] starts no more than there are classes.
pub fn default_jobs() -> usize {
    let usable = std::thread::available_parallelism().map_or(1, usize::from);
    let siblings: Vec<String> = std::fs::read_dir("/sys/devices/system/cpu")
        .map(|d| d.flatten().filter_map(|e| std::fs::read_to_string(e.path().join("topology/thread_siblings_list")).ok()).collect())
        .unwrap_or_default();
    host_art::physical_cores(&siblings).unwrap_or(usable.div_ceil(2)).min(usable).max(1)
}

/// Runs the job.
pub fn run(job: &Job<'_>) -> Result<Report> {
    if job.tests.is_empty() {
        return Err(Error::Setup("no test files: give the dex, jar or APK holding the tests".into()));
    }
    if let Some(f) = job.filter {
        host_test::check_filter(f).map_err(Error::Setup)?;
    }
    inputs::check(job.tests)?;
    inputs::check_classpath(job.classpath)?;
    let started = Instant::now();
    let mut pids = Vec::new();
    let mut classpath: Vec<PathBuf> = job.tests.to_vec();
    classpath.extend(job.classpath.iter().cloned());
    let scan = |args: &mut Vec<String>| {
        for t in job.tests {
            args.push("--scan".into());
            args.push(t.display().to_string());
        }
    };
    let process = |dir: PathBuf, args: &[String], canceled: &(dyn Fn() -> bool + Sync)| -> Result<Outcome> {
        launch::run(&Request {
            runtime: job.runtime,
            work: &dir,
            classpath: &classpath,
            framework: job.framework,
            runner_args: args,
            libraries: None,
            image: None,
            options: &[],
            env: &[],
            cwd: job.cwd,
            confine: None,
            stdin: None,
            timeout: job.timeout,
            output_limit: job.output_limit,
            on_start: job.on_start,
            canceled,
        })
    };

    let jobs = job.jobs.max(1);
    let mut outcomes: Vec<Outcome> = Vec::new();
    let mut note = None;
    let mut shards = Vec::new();
    if jobs == 1 {
        let mut args = Vec::new();
        scan(&mut args);
        if let Some(f) = job.filter {
            args.extend(["--filter".into(), f.to_owned()]);
        }
        outcomes.push(process(job.work.join("shard-1"), &args, job.canceled)?);
    } else {
        // List, narrow, split.
        let mut args = vec!["--list".to_owned()];
        scan(&mut args);
        if let Some(f) = job.filter {
            args.extend(["--filter".into(), f.to_owned()]);
        }
        let listing = process(job.work.join("list"), &args, job.canceled)?;
        pids.push(listing.pid);
        let mut events = host_test::parse(&listing.results);
        if !events.done || listing.canceled {
            // Candidates, not classes known to hold tests: a listing that died ran none of them.
            events.classes.clear();
            let run = host_test::build(events, listing.ending.clone());
            return Ok(Report {
                run,
                pids,
                output: listing.output,
                output_truncated: listing.truncated,
                shards: 0,
                elapsed: started.elapsed(),
                canceled: listing.canceled,
            });
        }
        let class_part = job.filter.map(|f| host_test::split_filter(f).0);
        let mut classes: Vec<String> = events.classes.into_iter().filter(|c| class_part.is_none_or(|p| host_test::glob(p, c))).collect();
        classes.retain(|c| c != "SimeeRunner");
        shards = host_test::shard(&classes, jobs);
        if shards.is_empty() {
            note = Some("no class of the test files matches the filter".to_owned());
        }
        let results: Mutex<Vec<(usize, Result<Outcome>)>> = Mutex::new(Vec::new());
        // `canceled` is asked on this thread alone: a caller may know the call by its thread.
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let mut running = Vec::new();
            for (i, names) in shards.iter().enumerate() {
                let (results, process, stop, scan) = (&results, &process, &stop, &scan);
                running.push(scope.spawn(move || {
                    let dir = job.work.join(format!("shard-{}", i + 1));
                    let outcome = std::fs::create_dir_all(&dir).map_err(Error::io(&dir)).and_then(|()| {
                        let list = dir.join("classes.txt");
                        std::fs::write(&list, names.join("\n") + "\n").map_err(Error::io(&list))?;
                        let mut args = vec!["--select-file".to_owned(), list.display().to_string()];
                        scan(&mut args);
                        if let Some(f) = job.filter {
                            args.extend(["--filter".into(), f.to_owned()]);
                        }
                        process(dir, &args, &|| stop.load(Ordering::Relaxed))
                    });
                    results.lock().unwrap_or_else(|p| p.into_inner()).push((i, outcome));
                }));
            }
            let pace = Pace::new(Duration::from_millis(20));
            while running.iter().any(|r| !r.is_finished()) {
                if (job.canceled)() {
                    stop.store(true, Ordering::Relaxed);
                }
                pace.rest();
            }
        });
        let mut got = results.into_inner().unwrap_or_else(|p| p.into_inner());
        got.sort_by_key(|(i, _)| *i);
        for (_, outcome) in got {
            outcomes.push(outcome?);
        }
    }

    let many = outcomes.len() > 1;
    let mut output = Vec::new();
    let mut truncated = false;
    let mut canceled = false;
    let mut runs = Vec::new();
    for (i, o) in outcomes.iter().enumerate() {
        pids.push(o.pid);
        canceled |= o.canceled;
        truncated |= o.truncated;
        if many {
            output.extend(format!("--- shard {} ---\n", i + 1).bytes());
        }
        output.extend(&o.output);
        let mut events = host_test::parse(&o.results);
        // It died before it named the classes it was given.
        if let Some(names) = shards.get(i).filter(|_| !events.announced && events.selected.is_empty()) {
            events.selected.clone_from(names);
        }
        runs.push(host_test::build(events, o.ending.clone()));
    }
    let mut run = host_test::merge(runs);
    if let Some(n) = note {
        run.notes.push(n);
    }
    // A run that was canceled isn't a crash of the runtime, whatever signal ended it.
    if canceled {
        run.notes.push("canceled: the test processes were killed".into());
    }
    if output.len() > job.output_limit {
        let cut = output.len() - job.output_limit;
        output.drain(..cut);
        truncated = true;
    }
    Ok(Report { run, pids, output, output_truncated: truncated, shards: outcomes.len(), elapsed: started.elapsed(), canceled })
}

#[cfg(all(test, unix))]
mod tests;
