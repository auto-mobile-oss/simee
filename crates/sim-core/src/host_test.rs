//! `host_test`'s results (#4486): the runner's protocol on host ART and the answer, in the shape
//! of an instrumentation run.
//!
//! The runner (`crates/emu-hostart/runner/SimeeRunner.java`) appends one JSON object per line to a
//! results file, flushing each: `class` for every class that holds tests before the first one runs,
//! `started` before a test, `finished` after it, `class_done` after a class, `done` once at the
//! end. The host reads the file after the process ends, so a test that calls `System.exit`, hangs
//! or takes the runtime down leaves a `started` with no `finished`, classes with no `class_done`
//! and a file with no `done`: [`build`] reports each as what it was, never as a pass and never by
//! leaving it out. A class D8 refused never reaches the runner: [`with_rejected`] adds it.
//!
//! The shape is `am instrument`'s: each test has `class`, `test`, a `status` named for the
//! instrumentation status code (`ok` 0, `error` -1, `failure` -2, `ignored` -3,
//! `assumption_failure` -4) with the `code` beside it, and a `stack` for a test that didn't pass;
//! the run has the counts `Tests run`, `Failures` and `Errors` are made of and a `summary` line in
//! instrumentation's words (`OK (3 tests)`, `FAILURES!!! Tests run: 3, Failures: 1`). Gradle's
//! JUnit XML reads into the same records ([`crate::junit_xml`]), so the two backends answer alike.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::{Value, json};

/// How many bytes of a failing test's stack the answer keeps.
pub const STACK_MAX: usize = 8192;

/// A test's outcome: `am instrument`'s status codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok,
    /// An assertion failed (`AssertionError`, JUnit's `ComparisonFailure`).
    Failure,
    /// Any other throwable, or a class that didn't load or initialize.
    Error,
    Ignored,
    AssumptionFailure,
}

impl Status {
    pub fn parse(name: &str) -> Option<Status> {
        Some(match name {
            "ok" => Status::Ok,
            "failure" => Status::Failure,
            "error" => Status::Error,
            "ignored" => Status::Ignored,
            "assumption_failure" => Status::AssumptionFailure,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Failure => "failure",
            Status::Error => "error",
            Status::Ignored => "ignored",
            Status::AssumptionFailure => "assumption_failure",
        }
    }

    /// The instrumentation status code.
    pub fn code(self) -> i32 {
        match self {
            Status::Ok => 0,
            Status::Error => -1,
            Status::Failure => -2,
            Status::Ignored => -3,
            Status::AssumptionFailure => -4,
        }
    }

    /// Whether the run fails for it: a failure or an error.
    pub fn is_bad(self) -> bool {
        matches!(self, Status::Failure | Status::Error)
    }
}

/// One test's result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Test {
    pub class: String,
    pub test: String,
    pub status: Status,
    pub duration_ms: u64,
    /// The throwable's stack, or why the test didn't run; cut to [`STACK_MAX`].
    pub stack: Option<String>,
}

impl Test {
    pub fn to_json(&self, current: usize) -> Value {
        let mut v = json!({
            "class": self.class, "test": self.test, "status": self.status.name(), "code": self.status.code(),
            "current": current, "duration_ms": self.duration_ms,
        });
        if let Some(stack) = &self.stack {
            v["stack"] = Value::from(stack.as_str());
        }
        v
    }
}

/// The text of `s` cut to at most [`STACK_MAX`] bytes on a character boundary.
pub fn bound_stack(s: &str) -> String {
    if s.len() <= STACK_MAX {
        return s.to_owned();
    }
    let mut end = STACK_MAX;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Line {
    Started {
        class: String,
        test: String,
    },
    Finished {
        class: String,
        test: String,
        status: String,
        #[serde(default)]
        ms: u64,
        stack: Option<String>,
    },
    Done {
        #[serde(default)]
        engines: Vec<String>,
    },
    /// A class that holds tests, or one candidate class from the runner's `--list`.
    Class {
        name: String,
    },
    /// A class every test of which has been reported.
    ClassDone {
        name: String,
    },
    /// A class the runner is about to read, before it knows whether the class holds tests.
    Selected {
        name: String,
    },
    /// Every class that holds tests has been named.
    Announced,
}

/// What a results file holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Events {
    pub tests: Vec<Test>,
    /// The tests that started and never finished, in the order they started: what the process was
    /// running when it ended (several when an engine runs tests side by side).
    pub unfinished: Vec<(String, String)>,
    /// Whether the runner wrote `done`: the run reached its end.
    pub done: bool,
    /// The engines that ran tests (`platform`, `junit4`).
    pub engines: Vec<String>,
    /// The classes the run was to run (a `--list` run: the candidates), in the runner's order.
    pub classes: Vec<String>,
    /// The classes that were run to their end.
    pub classes_done: BTreeSet<String>,
    /// The classes the runner was still reading: empty once it has named those that hold tests.
    pub selected: Vec<String>,
    /// Whether it got that far.
    pub announced: bool,
    /// Lines that weren't a record (a torn last line after a kill, or anything else).
    pub unreadable: usize,
}

/// Reads a results file. A line that isn't a record is counted, never an error: a process that
/// was killed mid-write leaves a torn last line, and the records before it still count.
pub fn parse(text: &str) -> Events {
    let mut e = Events::default();
    let mut open: Vec<(String, String)> = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str::<Line>(line) {
            Ok(Line::Started { class, test }) => open.push((class, test)),
            Ok(Line::Finished { class, test, status, ms, stack }) => {
                let Some(status) = Status::parse(&status) else {
                    e.unreadable += 1;
                    continue;
                };
                if let Some(at) = open.iter().rposition(|(c, t)| *c == class && *t == test) {
                    open.remove(at);
                }
                e.tests.push(Test { class, test, status, duration_ms: ms, stack: stack.map(|s| bound_stack(&s)) });
            }
            Ok(Line::Done { engines }) => {
                e.done = true;
                e.engines = engines;
            }
            Ok(Line::Class { name }) => e.classes.push(name),
            Ok(Line::ClassDone { name }) => {
                e.classes_done.insert(name);
            }
            Ok(Line::Selected { name }) => e.selected.push(name),
            Ok(Line::Announced) => {
                e.announced = true;
                e.selected.clear();
            }
            Err(_) => e.unreadable += 1,
        }
    }
    e.unfinished = open;
    e
}

/// Splits `classes` into at most `jobs` shards, each the classes at every `jobs`-th place of the
/// sorted list, so one slow class family doesn't land in one shard and the split is the same on
/// every run. No shard is empty.
pub fn shard(classes: &[String], jobs: usize) -> Vec<Vec<String>> {
    let jobs = jobs.clamp(1, classes.len().max(1));
    let mut sorted = classes.to_vec();
    sorted.sort();
    sorted.dedup();
    let mut shards = vec![Vec::new(); jobs.min(sorted.len().max(1))];
    let n = shards.len();
    for (i, c) in sorted.into_iter().enumerate() {
        shards[i % n].push(c);
    }
    shards.retain(|s| !s.is_empty());
    shards
}

/// `*` matches any run of characters (dots included); everything else matches itself. The
/// runner's `--filter` globs the same way.
pub fn glob(pattern: &str, s: &str) -> bool {
    let (p, s): (Vec<char>, Vec<char>) = (pattern.chars().collect(), s.chars().collect());
    let (mut pi, mut si, mut star, mut mark) = (0, 0, None, 0);
    while si < s.len() {
        if p.get(pi) == Some(&'*') {
            star = Some(pi);
            pi += 1;
            mark = si;
        } else if p.get(pi) == Some(&s[si]) {
            pi += 1;
            si += 1;
        } else if let Some(at) = star {
            pi = at + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// A filter's two parts: `Class` or `pkg.*` before the `#`, `method` after it.
pub fn split_filter(filter: &str) -> (&str, Option<&str>) {
    match filter.split_once('#') {
        Some((class, method)) => (class, Some(method)),
        None => (filter, None),
    }
}

/// Whether a filter's class part picks `class`, by its own name or through a class it is nested in:
/// an engine runs a nested class with its outer one, whose name is the one a caller gives.
pub fn selects_class(filter: Option<&str>, class: &str) -> bool {
    let Some(pattern) = filter.map(|f| split_filter(f).0) else { return true };
    glob(pattern, class) || class.match_indices('$').any(|(i, _)| glob(pattern, &class[..i]))
}

/// Whether a filter can mean something: not empty, no part empty and no control character. A space is a name's own: a
/// Kotlin test can be called `` `adds two numbers` ``.
pub fn check_filter(filter: &str) -> Result<(), String> {
    let (class, method) = split_filter(filter);
    if class.is_empty() || method.is_some_and(str::is_empty) || filter.chars().any(char::is_control) {
        return Err(format!(
            "filter `{filter}` isn't `Class`, `Class#method` or `pkg.*`: a class name with `*` for any run of characters, and after `#` a method name the same way, no control characters"
        ));
    }
    Ok(())
}

/// How the test process ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ending {
    /// The runner wrote `done` and the process ended (a stock run that finished is this too).
    Completed,
    /// The timeout passed and the process was killed.
    TimedOut { secs: u64 },
    /// The process ended on its own with no `done`: a test called `System.exit`, or the runner
    /// itself failed.
    Exited { code: i32 },
    /// A signal ended it: the runtime crashed (or was killed from outside).
    Crashed { signal: i32 },
}

impl Ending {
    pub fn name(&self) -> &'static str {
        match self {
            Ending::Completed => "completed",
            Ending::TimedOut { .. } => "timeout",
            Ending::Exited { .. } => "exit",
            Ending::Crashed { .. } => "crash",
        }
    }

    fn to_json(&self, during: Option<&(String, String)>) -> Value {
        let mut v = json!({"kind": self.name()});
        match self {
            Ending::Completed => {}
            Ending::TimedOut { secs } => v["timeout_s"] = (*secs).into(),
            Ending::Exited { code } => v["exit_code"] = (*code).into(),
            Ending::Crashed { signal } => v["signal"] = (*signal).into(),
        }
        if let Some((class, test)) = during.filter(|_| *self != Ending::Completed) {
            v["during"] = json!({"class": class, "test": test});
        }
        v
    }

    /// What ended the process and `when`: the text the record of a test it took with it carries.
    fn why(&self, when: &str) -> String {
        match self {
            Ending::Completed => format!("the runner finished {when}"),
            Ending::TimedOut { secs } => format!("the test run hit its {secs} s timeout {when}, and the process was killed"),
            Ending::Exited { code } => format!("the process exited with code {code} {when} (System.exit, or the runtime stopped)"),
            Ending::Crashed { signal } => format!("the runtime died of signal {signal} {when}"),
        }
    }
}

/// A run's answer: the tests and how the process ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub tests: Vec<Test>,
    pub ending: Ending,
    /// The test the process was running when it ended (the last `started` with no `finished`).
    pub during: Option<(String, String)>,
    /// Things worth saying: lines that weren't records, a run that ended between tests.
    pub notes: Vec<String>,
}

/// The test name of a record that stands for a whole class.
pub const WHOLE_CLASS: &str = "<class>";

/// The run from a results file and the way the process ended. A test that started and never
/// finished is an `error` record that says how the process ended, and so is ([`WHOLE_CLASS`]) each
/// class it was to run and didn't get to the end of; an ending other than
/// [`Ending::Completed`] with nothing in flight (the runtime died between tests, or before the
/// first) is said in `notes` and keeps [`Run::passed`] false. A process that ended with no `done`
/// is never [`Ending::Completed`]: it is an exit, with the code it gave.
pub fn build(events: Events, ending: Ending) -> Run {
    let mut tests = events.tests;
    let mut notes = Vec::new();
    // A runner that ended on its own with no `done` (a test called System.exit(0)) is an exit.
    let ending = match (&ending, events.done) {
        (Ending::Completed, false) => Ending::Exited { code: 0 },
        _ => ending,
    };
    let error = |class: &str, test: &str, why: String| Test {
        class: class.to_owned(),
        test: test.to_owned(),
        status: Status::Error,
        duration_ms: 0,
        stack: Some(why),
    };
    // A `done` after a started-only test means the runner moved on without it: not a death.
    let ended = if events.done { &Ending::Completed } else { &ending };
    let mut lost = Vec::new();
    for class in events.classes.iter().filter(|c| !events.classes_done.contains(*c)) {
        // The class of a test in flight says so below; one whose tests ran in part is still cut short.
        if !events.unfinished.iter().any(|(c, _)| c == class) {
            let part = if tests.iter().any(|t| t.class == *class) { "the end of this class" } else { "this class ran" };
            lost.push(error(class, WHOLE_CLASS, ended.why(&format!("before {part}"))));
        }
    }
    // It died while it read the classes, so which of them hold tests isn't known: each one it hadn't
    // answered for is named, since its tests, if it has any, never ran.
    if !events.done && !events.announced {
        for class in events.selected.iter().filter(|c| !events.classes.contains(c)) {
            if !tests.iter().any(|t| t.class == *class) && !events.unfinished.iter().any(|(c, _)| c == class) {
                lost.push(error(class, WHOLE_CLASS, ended.why("before it could tell whether this class holds tests")));
            }
        }
    }
    for (class, test) in &events.unfinished {
        lost.push(error(class, test, ended.why("while this test ran")));
    }
    if events.unfinished.is_empty() && ending != Ending::Completed {
        notes.push(ending.why(if events.done { "after its last test" } else { "between tests" }));
    }
    tests.extend(lost);
    if events.unreadable > 0 {
        notes.push(format!("{} line(s) of the results file weren't records", events.unreadable));
    }
    Run::new(tests, ending, events.unfinished.last().cloned(), notes)
}

/// The entry of a dexed jar that lists the classes D8 refused, as `crates/emu-hostart/prepare/test-dex.py`
/// and `bazel/android/testing/HostArtDexer.kt` write it.
pub const REJECTED_ENTRY: &str = "META-INF/simee/rejected.json";

/// A class that isn't in the dex because D8 refused it.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Rejected {
    pub class: String,
    pub reason: String,
    /// Whether it is one of the module's test classes, not something they need.
    pub test: bool,
}

/// The run with the classes D8 refused in it: each test class the filter selects is an `error` of
/// the class, since its tests never ran, and what the tests need is said in a note (a test that uses
/// such a class fails on its own).
pub fn with_rejected(run: Run, rejected: &[Rejected], filter: Option<&str>) -> Run {
    let Run { mut tests, ending, during, mut notes } = run;
    let (own, needed): (Vec<&Rejected>, Vec<&Rejected>) = rejected.iter().partition(|r| r.test);
    // A class nested in a refused one can't be read without it; the refused class's record says why.
    let refused: BTreeSet<&str> = own.iter().map(|r| r.class.as_str()).filter(|c| selects_class(filter, c)).collect();
    tests.retain(|t| t.test != WHOLE_CLASS || !t.class.match_indices('$').any(|(i, _)| refused.contains(&t.class[..i])));
    for r in own.iter().filter(|r| refused.contains(r.class.as_str())) {
        // A refused class's own nested classes and lambdas go with it.
        if r.class.match_indices('$').any(|(i, _)| refused.contains(&r.class[..i])) {
            continue;
        }
        let why = format!("this class can't run on ART: D8 refused it: {}", r.reason);
        tests.push(Test {
            class: r.class.clone(),
            test: WHOLE_CLASS.to_owned(),
            status: Status::Error,
            duration_ms: 0,
            stack: Some(bound_stack(&why)),
        });
    }
    if !needed.is_empty() {
        let shown: Vec<&str> = needed.iter().map(|r| r.class.as_str()).take(10).collect();
        let more = if needed.len() > shown.len() { ", ..." } else { "" };
        notes.push(format!(
            "D8 refused {} class(es) the tests may need, so one that uses them fails: {}{more}",
            needed.len(),
            shown.join(", ")
        ));
    }
    Run::new(tests, ending, during, notes)
}

impl Run {
    /// A run with its tests grouped by class, classes in name order and each class's tests in the
    /// order they ran: the one order a native and a stock run (whose reports are one file per
    /// class) can agree on, whatever order the runtime listed the classes in.
    pub fn new(mut tests: Vec<Test>, ending: Ending, during: Option<(String, String)>, notes: Vec<String>) -> Run {
        tests.sort_by(|a, b| a.class.cmp(&b.class));
        Run { tests, ending, during, notes }
    }

    pub fn count(&self, status: Status) -> usize {
        self.tests.iter().filter(|t| t.status == status).count()
    }

    /// Whether the run counts as a pass: it ended on its own, ran at least one test, and none
    /// failed or errored.
    pub fn passed(&self) -> bool {
        self.ending == Ending::Completed && !self.tests.is_empty() && !self.tests.iter().any(|t| t.status.is_bad())
    }

    /// The run's status word: `passed`, `failed` (a test failed or errored), `timeout`, `exit`,
    /// `crash`, or `no_tests` when it ended well and found nothing to run.
    pub fn status(&self) -> &'static str {
        match &self.ending {
            Ending::Completed if self.tests.iter().any(|t| t.status.is_bad()) => "failed",
            Ending::Completed if self.tests.is_empty() => "no_tests",
            Ending::Completed => "passed",
            other => other.name(),
        }
    }

    /// Instrumentation's final line: `OK (3 tests)` or `FAILURES!!! Tests run: 3, Failures: 1`.
    pub fn summary(&self) -> String {
        let run = self.tests.iter().filter(|t| !matches!(t.status, Status::Ignored | Status::AssumptionFailure)).count();
        let bad = self.tests.iter().filter(|t| t.status.is_bad()).count();
        if bad == 0 && self.ending == Ending::Completed {
            format!("OK ({run} test{})", if run == 1 { "" } else { "s" })
        } else {
            format!("FAILURES!!! Tests run: {run}, Failures: {}", self.count(Status::Failure) + self.count(Status::Error))
        }
    }

    /// The run as the method answers it: the counts, the tests in order, how the process ended. It
    /// has no duration: each test's is cut to whole milliseconds, so thousands of short ones sum to
    /// far less than they took. The caller, which timed the run, adds `duration_ms`.
    pub fn to_json(&self) -> Value {
        let tests: Vec<Value> = self.tests.iter().enumerate().map(|(i, t)| t.to_json(i + 1)).collect();
        let mut v = json!({
            "status": self.status(),
            "passed": self.passed(),
            "summary": self.summary(),
            "tests": self.tests.len(),
            "ok": self.count(Status::Ok),
            "failures": self.count(Status::Failure),
            "errors": self.count(Status::Error),
            "ignored": self.count(Status::Ignored),
            "assumption_failures": self.count(Status::AssumptionFailure),
            "ending": self.ending.to_json(self.during.as_ref()),
            "results": tests,
        });
        if !self.notes.is_empty() {
            v["notes"] = json!(self.notes);
        }
        v
    }

    /// Counts per class: `class -> (tests, bad)`, the part of a report people read first.
    pub fn by_class(&self) -> BTreeMap<&str, (usize, usize)> {
        let mut m: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
        for t in &self.tests {
            let e = m.entry(t.class.as_str()).or_default();
            e.0 += 1;
            e.1 += usize::from(t.status.is_bad());
        }
        m
    }
}

/// Joins the runs of one test run's shards: their tests grouped by class, the worst ending, every note.
/// Any shard that didn't end well makes the whole run end that way.
pub fn merge(runs: Vec<Run>) -> Run {
    let mut tests = Vec::new();
    let mut notes = Vec::new();
    let mut ending = Ending::Completed;
    let mut during = None;
    for r in runs {
        tests.extend(r.tests);
        notes.extend(r.notes);
        if ending == Ending::Completed && r.ending != Ending::Completed {
            ending = r.ending;
            during = r.during;
        }
    }
    Run::new(tests, ending, during, notes)
}

#[cfg(test)]
#[path = "host_test_tests.rs"]
mod tests;
