//! An `androidTest` suite on one or more devices (#5475): what `am instrument -r` prints, and the
//! queue that hands tests to the next free device.
//!
//! The queue holds every test the suite's listing named until something says how it went. An item is
//! one class; a class whose process died goes back with the tests it hadn't reached, so a crash or a
//! hang costs the test it was in and no other. A test nobody ever reported is an `error`, never
//! missing and never a pass.

use std::collections::{BTreeMap, VecDeque};

use crate::host_test::{Status, Test, bound_stack};

/// `am instrument`'s code for a test that starts; the finished ones are [`Status`]'s.
const STARTED: i32 = 1;
/// `INSTRUMENTATION_CODE` of a run that reached its end (`Activity.RESULT_OK`).
const RUN_DONE: i32 = -1;

/// A test by class and method.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Name {
    pub class: String,
    pub test: String,
}

impl Name {
    pub fn new(class: &str, test: &str) -> Name {
        Name { class: class.to_owned(), test: test.to_owned() }
    }
}

/// What one `am instrument -r` printed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Output {
    pub tests: Vec<Test>,
    /// The test that started and never finished: what the process was in when it ended.
    pub unfinished: Option<Name>,
    /// Whether the run reached its end.
    pub done: bool,
    /// Why it didn't, in the system's words (`Process crashed.`, a missing runner).
    pub reason: Option<String>,
}

/// Reads `am instrument -r`'s output as it comes, a line at a time.
#[derive(Debug, Default)]
pub struct Reader {
    out: Output,
    bundle: BTreeMap<String, String>,
    result: BTreeMap<String, String>,
    /// The key a line with no prefix goes on with, and whether it is the run's result's.
    open: Option<(bool, String)>,
    /// When the running test started, in the caller's milliseconds.
    started_ms: u64,
    ended: bool,
}

impl Reader {
    /// One line, read at `now_ms` on a clock of the caller's: a test's duration is between its lines.
    pub fn line(&mut self, line: &str, now_ms: u64) {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(rest) = line.strip_prefix("INSTRUMENTATION_STATUS: ") {
            self.field(false, rest);
        } else if let Some(rest) = line.strip_prefix("INSTRUMENTATION_RESULT: ") {
            self.field(true, rest);
        } else if let Some(rest) = line.strip_prefix("INSTRUMENTATION_STATUS_CODE: ") {
            self.open = None;
            let bundle = std::mem::take(&mut self.bundle);
            if let Ok(code) = rest.trim().parse() {
                self.status(code, bundle, now_ms);
            }
        } else if let Some(rest) = line.strip_prefix("INSTRUMENTATION_CODE: ") {
            self.open = None;
            self.ended = rest.trim().parse() == Ok(RUN_DONE);
        } else if let Some(rest) = line.strip_prefix("INSTRUMENTATION_FAILED: ").or_else(|| line.strip_prefix("INSTRUMENTATION_ABORTED: "))
        {
            self.open = None;
            self.out.reason.get_or_insert_with(|| rest.trim().to_owned());
        } else if let Some((result, key)) = &self.open {
            let map = if *result { &mut self.result } else { &mut self.bundle };
            if let Some(value) = map.get_mut(key) {
                value.push('\n');
                value.push_str(line);
            }
        }
    }

    fn field(&mut self, result: bool, rest: &str) {
        let (key, value) = rest.split_once('=').unwrap_or((rest, ""));
        let map = if result { &mut self.result } else { &mut self.bundle };
        map.insert(key.to_owned(), value.to_owned());
        self.open = Some((result, key.to_owned()));
    }

    fn status(&mut self, code: i32, mut bundle: BTreeMap<String, String>, now_ms: u64) {
        let (Some(class), Some(test)) = (bundle.remove("class"), bundle.remove("test")) else {
            // A status of the runner's own with no test in it, such as `Error=Unable to find ...`.
            if let Some(error) = bundle.remove("Error") {
                self.out.reason.get_or_insert(error);
            }
            return;
        };
        if code == STARTED {
            self.out.unfinished = Some(Name { class, test });
            self.started_ms = now_ms;
            return;
        }
        let status = match code {
            0 => Status::Ok,
            -2 => Status::Failure,
            -3 => Status::Ignored,
            -4 => Status::AssumptionFailure,
            _ => Status::Error,
        };
        let stack = bundle.remove("stack").map(|s| s.trim_end().to_owned()).filter(|s| !s.is_empty());
        // The runner calls every throwable a failure; only an assertion's is one here, as in `host_test`.
        let status = match (&stack, status) {
            (Some(s), Status::Failure) if !is_assertion(s) => Status::Error,
            _ => status,
        };
        let running = self.out.unfinished.take_if(|n| n.class == class && n.test == test);
        let duration_ms = if running.is_some() { now_ms.saturating_sub(self.started_ms) } else { 0 };
        self.out.tests.push(Test { class, test, status, duration_ms, stack: stack.map(|s| bound_stack(&s)) });
    }

    /// The test running now, and since when.
    pub fn running(&self) -> Option<(&Name, u64)> {
        self.out.unfinished.as_ref().map(|n| (n, self.started_ms))
    }

    /// What was read, once the command ended.
    pub fn finish(mut self) -> Output {
        let said = ["longMsg", "shortMsg"].iter().find_map(|k| self.result.remove(*k));
        if let Some(said) = said {
            self.out.reason = Some(said);
        }
        self.out.done = self.ended && self.out.reason.is_none() && self.out.unfinished.is_none();
        self.out
    }
}

/// An instrumentation a test APK declares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declared {
    /// The test APK's package.
    pub package: String,
    /// The runner's class, whole.
    pub runner: String,
    /// The app under test.
    pub target: String,
}

impl Declared {
    /// The first instrumentation in an APK's binary manifest.
    pub fn of(manifest: &[u8]) -> Result<Declared, String> {
        let elements = crate::axml::elements(manifest).ok_or("its AndroidManifest.xml isn't binary XML")?;
        let mut package = None;
        for e in elements {
            let e = e?;
            if e.is("manifest") {
                package = e.attr(false, "package").and_then(|a| a.text());
            } else if e.is("instrumentation") {
                let text = |name| e.attr(true, name).and_then(|a| a.text());
                let (Some(package), Some(name), Some(target)) = (package, text("name"), text("targetPackage")) else {
                    return Err("its <instrumentation> has no name or no targetPackage".into());
                };
                let runner = match name.strip_prefix('.') {
                    Some(rest) => format!("{package}.{rest}"),
                    None if !name.contains('.') => format!("{package}.{name}"),
                    None => name,
                };
                return Ok(Declared { package, runner, target });
            }
        }
        Err("it declares no <instrumentation>: this isn't a test APK".into())
    }

    /// `am instrument`'s name for it.
    pub fn component(&self) -> String {
        format!("{}/{}", self.package, self.runner)
    }
}

/// Whether a stack is an assertion's: `AssertionError`, JUnit's comparison failures, opentest4j's.
fn is_assertion(stack: &str) -> bool {
    let class = stack.split([':', '\n']).next().unwrap_or("").trim();
    let name = class.rsplit(['.', '$']).next().unwrap_or(class);
    name.contains("Assert") || name.contains("ComparisonFailure")
}

/// What a device is to run in one instrumentation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub class: String,
    /// The class's tests to run, in the listing's order.
    pub tests: Vec<String>,
    /// Whether that is every test the class has.
    pub whole: bool,
}

impl Item {
    /// The runner's `class` argument: the class, or the tests left of one that was cut short.
    pub fn argument(&self) -> String {
        if self.whole {
            return self.class.clone();
        }
        self.tests.iter().map(|t| format!("{}#{t}", self.class)).collect::<Vec<_>>().join(",")
    }
}

/// How an item's instrumentation ended, for the tests it leaves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// The command ended; the output says whether the run did.
    Exited,
    /// The running test passed its time and the app was stopped.
    TimedOut { secs: u64 },
    /// The device went away. Nothing it hadn't reported counts against a test.
    DeviceLost,
}

/// The suite's tests, on their way to devices.
#[derive(Debug, Default)]
pub struct Queue {
    waiting: VecDeque<Item>,
    /// Items on a device.
    out: usize,
    tests: Vec<Test>,
}

impl Queue {
    /// A queue of the tests a listing named, a class an item, in the listing's order.
    pub fn new(names: &[Name]) -> Queue {
        Queue::of(names, |_| true)
    }

    /// [`Queue::new`] with the tests `keep` picks; a class it keeps in part runs by its tests' names.
    pub fn of(names: &[Name], keep: impl Fn(&Name) -> bool) -> Queue {
        let mut waiting: VecDeque<Item> = VecDeque::new();
        let mut at = BTreeMap::new();
        for n in names {
            let i = *at.entry(n.class.as_str()).or_insert_with(|| {
                waiting.push_back(Item { class: n.class.clone(), tests: Vec::new(), whole: true });
                waiting.len() - 1
            });
            if keep(n) {
                waiting[i].tests.push(n.test.clone());
            } else {
                waiting[i].whole = false;
            }
        }
        waiting.retain(|i| !i.tests.is_empty());
        Queue { waiting, ..Queue::default() }
    }

    /// The next item for a free device. None is not the end while [`Queue::idle`] is false: an item
    /// on another device may come back.
    pub fn take(&mut self) -> Option<Item> {
        let item = self.waiting.pop_front()?;
        self.out += 1;
        Some(item)
    }

    /// Whether nothing waits and nothing runs.
    pub fn idle(&self) -> bool {
        self.waiting.is_empty() && self.out == 0
    }

    /// How many results there are so far.
    pub fn reported(&self) -> usize {
        self.tests.len()
    }

    /// How an item went. `log` is what the device's log says of a death, for the test it took.
    pub fn done(&mut self, item: Item, output: Output, end: &End, log: Option<&str>) {
        self.out = self.out.saturating_sub(1);
        let mut left = item.tests;
        // One listed test is one result: parameters can give two the same name.
        for t in &output.tests {
            if let Some(i) = left.iter().position(|l| *l == t.test) {
                left.remove(i);
            }
        }
        let reported = !output.tests.is_empty();
        self.tests.extend(output.tests);
        let back = |tests: Vec<String>| Item { class: item.class.clone(), tests, whole: false };
        if *end == End::DeviceLost {
            // Another device runs it again, first: the run waits for it.
            if !left.is_empty() {
                let whole = item.whole && !reported;
                self.waiting.push_front(Item { whole, ..back(left) });
            }
            return;
        }
        let said = output.reason.as_deref().map(|r| format!(": {r}")).unwrap_or_default();
        let log = log.filter(|l| !l.is_empty()).map(|l| format!("\n{l}")).unwrap_or_default();
        let ended = match end {
            End::TimedOut { secs } => format!("it was still running after {secs} s, and the app was stopped"),
            _ => format!("the app's process ended while this test ran{said}"),
        };
        if let Some(n) = output.unfinished {
            if let Some(i) = left.iter().position(|l| *l == n.test) {
                left.remove(i);
            }
            self.error(&n.class, &n.test, format!("{ended}{log}"));
            if !left.is_empty() {
                self.waiting.push_front(back(left));
            }
            return;
        }
        if left.is_empty() {
            return;
        }
        // It ended between tests. With a result it got further, so the rest is worth another run;
        // with none, another run would end the same way.
        if reported && !output.done {
            self.waiting.push_front(back(left));
            return;
        }
        let why = if output.done {
            "the listing named this test and the run ended without it".to_owned()
        } else {
            format!("the run ended before this test{said}{log}")
        };
        for test in left {
            self.error(&item.class, &test, why.clone());
        }
    }

    fn error(&mut self, class: &str, test: &str, why: String) {
        self.tests.push(Test {
            class: class.to_owned(),
            test: test.to_owned(),
            status: Status::Error,
            duration_ms: 0,
            stack: Some(bound_stack(&why)),
        });
    }

    /// Every result, each class's tests by name: the order doesn't say which device ran what. What
    /// never got to a device, because none is left, is an error that says `why`.
    pub fn finish(mut self, why: &str) -> Vec<Test> {
        for item in std::mem::take(&mut self.waiting) {
            for test in &item.tests {
                self.error(&item.class, test, why.to_owned());
            }
        }
        self.tests.sort_by(|a, b| (&a.class, &a.test).cmp(&(&b.class, &b.test)));
        self.tests
    }
}

#[cfg(test)]
#[path = "instrument_tests.rs"]
mod tests;
