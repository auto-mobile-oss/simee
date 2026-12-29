//! `android_test` (#5475): an `androidTest` suite (an app APK and its test APK) on one or more
//! running devices at once, answered with one report in `host_test`'s shape.
//!
//! The suite is listed once, on the first device, and each device then takes the next class from
//! [`sim_core::instrument::Queue`] when it is free, so a slow class holds one device and not the run.
//! Each class is an `am instrument` of its own. One whose process died gives the test it was in an
//! error with the device's crash log, and the rest of its tests go back to the queue; so does one
//! that says nothing for `test_timeout_s`, whose app is stopped. A device that goes away gives its
//! class back and is out of the run.
//!
//! Both backends run the same command: native over simee's own adb client, stock through the `adb`
//! binary. The installs go through `install` in the method table, which also refuses a device that
//! another owner holds.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_android::apps::{Adb, shell_quote};
use sim_android::logcat::LogcatStream;
use sim_core::host_test::{self, Ending, Run};
use sim_core::instrument::{Declared, End, Item, Name, Output, Queue, Reader};
use sim_core::platform::Platform;

use crate::methods::Session;
use crate::params::{str_param, strings};

pub(crate) const METHODS: &[&str] = &["android_test"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// How long a test may say nothing, unless `test_timeout_s` says.
const DEFAULT_TEST_TIMEOUT_S: u64 = 300;
const MAX_TEST_TIMEOUT_S: u64 = 3600;
/// How often a waiting thread looks at the clock and at a cancel.
const POLL: Duration = Duration::from_millis(50);
/// How long a short guest command may take.
const SHELL: Duration = Duration::from_secs(20);
/// The lines of a crash log kept with the test it ended.
const LOG_LINES: usize = 80;

/// What the call asked for, checked.
#[derive(Debug)]
struct Request {
    devices: Vec<String>,
    app: PathBuf,
    test: PathBuf,
    filter: Option<String>,
    limit: Duration,
    declared: Declared,
}

/// `test_timeout_s`.
pub(crate) fn test_timeout(p: &Value) -> Result<Duration, String> {
    let secs = match p.get("test_timeout_s").filter(|v| !v.is_null()) {
        None => DEFAULT_TEST_TIMEOUT_S,
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=MAX_TEST_TIMEOUT_S).contains(n))
            .ok_or_else(|| format!("`test_timeout_s` is whole seconds from 1 to {MAX_TEST_TIMEOUT_S}, not {v}"))?,
    };
    Ok(Duration::from_secs(secs))
}

impl Request {
    fn parse(p: &Value) -> Result<Request, String> {
        let apk = |key: &str| -> Result<PathBuf, String> {
            let given = str_param(p, key).filter(|s| !s.is_empty()).ok_or_else(|| format!("missing `{key}`: an APK's path"))?;
            std::path::absolute(given).map_err(|e| format!("{given}: {e}"))
        };
        let devices = strings(p, "devices");
        if devices.is_empty() {
            return Err("missing `devices`: the running devices to use".into());
        }
        let limit = test_timeout(p)?;
        let filter = str_param(p, "filter").map(str::to_owned);
        if let Some(f) = &filter {
            host_test::check_filter(f)?;
        }
        let (app, test) = (apk("app_apk")?, apk("test_apk")?);
        if let Some(gone) = [&app, &test].into_iter().find(|f| !f.is_file()) {
            return Err(format!("{} isn't a file", gone.display()));
        }
        let at = |e: String| format!("{}: {e}", test.display());
        let bytes = std::fs::read(&test).map_err(|e| at(e.to_string()))?;
        let manifest = sim_core::apk_zip::Archive::read(&bytes).and_then(|a| a.get("AndroidManifest.xml", 4 << 20)).map_err(at)?;
        let declared = Declared::of(&manifest).map_err(at)?;
        Ok(Request { devices, app, test, filter, limit, declared })
    }

    fn keeps(&self, n: &Name) -> bool {
        let method = self.filter.as_deref().and_then(|f| host_test::split_filter(f).1);
        host_test::selects_class(self.filter.as_deref(), &n.class) && method.is_none_or(|m| host_test::glob(m, &n.test))
    }

    fn command(&self, extra: &str) -> String {
        format!("am instrument -w -r {extra} {}", shell_quote(&self.declared.component()))
    }
}

/// A device as the run needs it.
trait Phone: Sync {
    fn id(&self) -> &str;
    /// A short guest command's output.
    fn shell(&self, line: &str) -> Result<String, String>;
    /// A long one's, as it comes.
    fn stream(&self, line: &str) -> Result<LogcatStream, String>;
}

struct Guest {
    id: String,
    adb: Adb,
}

impl Phone for Guest {
    fn id(&self) -> &str {
        &self.id
    }
    fn shell(&self, line: &str) -> Result<String, String> {
        match self.adb.shell_output(line, SHELL)? {
            (true, text) => Ok(text),
            (false, text) => Err(format!("`{line}` failed: {}", text.trim())),
        }
    }
    fn stream(&self, line: &str) -> Result<LogcatStream, String> {
        self.adb.shell_stream(line)
    }
}

/// How one instrumentation went.
enum Ran {
    Ended(Output, End),
    /// The caller canceled the run.
    Canceled,
}

/// Runs `line` on `phone` until it ends, says nothing for `limit`, or `stop` is set.
fn instrument(phone: &dyn Phone, declared: &Declared, line: &str, limit: Duration, stop: &AtomicBool) -> Result<Ran, String> {
    let LogcatStream { reader, handle } = phone.stream(line)?;
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("simee-instrument".into())
        .spawn(move || {
            let mut reader = BufReader::new(reader);
            let mut line = Vec::new();
            while reader.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                let text = String::from_utf8_lossy(line.strip_suffix(b"\n").unwrap_or(&line)).into_owned();
                if tx.send(text).is_err() {
                    break;
                }
                line.clear();
            }
        })
        .map_err(|e| format!("cannot start a thread to read the tests: {e}"))?;
    let began = Instant::now();
    let mut heard = began;
    let mut read = Reader::default();
    // Ends the host's side, and then what still runs in the guest: the app, and with it `am`.
    let end = || {
        handle.stop();
        for package in [&declared.target, &declared.package] {
            let _ = phone.shell(&format!("am force-stop {package}"));
        }
    };
    loop {
        match rx.recv_timeout(POLL) {
            Ok(line) => {
                heard = Instant::now();
                read.line(&line, began.elapsed().as_millis() as u64);
            }
            Err(RecvTimeoutError::Disconnected) => {
                handle.stop();
                return Ok(Ran::Ended(read.finish(), End::Exited));
            }
            Err(RecvTimeoutError::Timeout) if stop.load(Ordering::Relaxed) => {
                end();
                return Ok(Ran::Canceled);
            }
            Err(RecvTimeoutError::Timeout) if heard.elapsed() >= limit => {
                end();
                return Ok(Ran::Ended(read.finish(), End::TimedOut { secs: limit.as_secs() }));
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// What a device did in the run.
#[derive(Debug, Default)]
struct Did {
    /// Results it reported.
    tests: usize,
    /// The classes, or rests of one, it ran.
    runs: usize,
    /// Why it left before the end.
    lost: Option<String>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The end of the device's crash log since `since` (its own clock's seconds).
fn crash_log(phone: &dyn Phone, since: Option<&str>) -> Option<String> {
    let text = phone.shell(&format!("logcat -b crash -d -v brief -T {}.000", since?)).ok()?;
    let lines: Vec<&str> = text.lines().filter(|l| !l.starts_with("---------")).collect();
    Some(lines[..lines.len().min(LOG_LINES)].join("\n"))
}

/// One device's part: the next item, until the queue has nothing left to give or to come back.
fn work(phone: &dyn Phone, req: &Request, queue: &Mutex<Queue>, stop: &AtomicBool) -> Did {
    let mut did = Did::default();
    loop {
        if stop.load(Ordering::Relaxed) {
            return did;
        }
        let item = {
            let mut q = lock(queue);
            if q.idle() {
                return did;
            }
            q.take()
        };
        let Some(item) = item else {
            std::thread::sleep(POLL);
            continue;
        };
        did.runs += 1;
        if let Err(why) = one(phone, req, item, queue, stop, &mut did) {
            did.lost = Some(why);
            return did;
        }
    }
}

/// One item on one device; an error is why the device is out of the run.
fn one(phone: &dyn Phone, req: &Request, item: Item, queue: &Mutex<Queue>, stop: &AtomicBool, did: &mut Did) -> Result<(), String> {
    let since = phone.shell("date +%s").ok().map(|t| t.trim().to_owned()).filter(|t| t.parse::<u64>().is_ok());
    let line = req.command(&format!("-e class {}", shell_quote(&item.argument())));
    let (output, end) = match instrument(phone, &req.declared, &line, req.limit, stop) {
        Ok(Ran::Ended(output, end)) => (output, end),
        // What it leaves isn't reported: the call answers that it was canceled.
        Ok(Ran::Canceled) => (Output::default(), End::DeviceLost),
        Err(why) => {
            lock(queue).done(item, Output::default(), &End::DeviceLost, None);
            return Err(why);
        }
    };
    did.tests += output.tests.len();
    if output.done || end != End::Exited {
        lock(queue).done(item, output, &end, None);
        return Ok(());
    }
    // The app's process died, or the device did.
    if let Err(why) = phone.shell("echo up") {
        lock(queue).done(item, output, &End::DeviceLost, None);
        return Err(why);
    }
    let log = crash_log(phone, since.as_deref());
    did.tests += usize::from(output.unfinished.is_some());
    lock(queue).done(item, output, &end, log.as_deref());
    Ok(())
}

/// Every test of the suite, listed on `phone` without running one.
fn list(phone: &dyn Phone, req: &Request, stop: &AtomicBool) -> Result<Vec<Name>, String> {
    match instrument(phone, &req.declared, &req.command("-e log true"), req.limit, stop)? {
        Ran::Canceled => Err("canceled".into()),
        Ran::Ended(output, _) if output.done => Ok(output.tests.into_iter().map(|t| Name { class: t.class, test: t.test }).collect()),
        Ran::Ended(output, end) => {
            let why = match (output.reason, end) {
                (Some(why), _) => why,
                (None, End::TimedOut { secs }) => format!("nothing for {secs} s"),
                (None, _) => "the command ended early".into(),
            };
            let log = crash_log(phone, Some("0")).filter(|l| !l.is_empty()).map(|l| format!("\n{l}")).unwrap_or_default();
            Err(format!("couldn't list the tests of {} on {}: {why}{log}", req.declared.component(), phone.id()))
        }
    }
}

/// The suite on every phone at once.
fn run(phones: &[&dyn Phone], req: &Request) -> Result<Value, String> {
    let clock = Instant::now();
    let stop = AtomicBool::new(false);
    // Waits on this thread, which has the caller's cancel and progress, for work on others.
    let watch = |finished: &dyn Fn() -> bool, tell: &dyn Fn()| {
        while !finished() {
            if crate::progress::call_canceled() {
                stop.store(true, Ordering::Relaxed);
            }
            tell();
            std::thread::sleep(POLL);
        }
    };
    let first = *phones.first().ok_or("no device to run on")?;
    let names = std::thread::scope(|scope| {
        let listing = scope.spawn(|| list(first, req, &stop));
        watch(&|| listing.is_finished(), &|| ());
        listing.join().unwrap_or_else(|_| Err("the listing's thread panicked".into()))
    })?;
    let list_ms = clock.elapsed().as_millis() as u64;
    let total = names.iter().filter(|n| req.keeps(n)).count() as u64;
    let queue = Mutex::new(Queue::of(&names, |n| req.keeps(n)));
    let did: Vec<Did> = std::thread::scope(|scope| {
        let threads: Vec<_> = phones.iter().map(|&phone| scope.spawn(|| work(phone, req, &queue, &stop))).collect();
        let told = std::cell::Cell::new(None);
        watch(&|| threads.iter().all(|t| t.is_finished()), &|| {
            let done = lock(&queue).reported() as u64;
            if told.replace(Some(done)) != Some(done) {
                crate::progress::call_step("testing", done, total, format!("{done} of {total} tests"));
            }
        });
        threads
            .into_iter()
            .map(|t| t.join().unwrap_or_else(|_| Did { lost: Some("its thread panicked".into()), ..Did::default() }))
            .collect()
    });
    if stop.load(Ordering::Relaxed) {
        return Err("canceled: the app under test was stopped on each device".into());
    }
    let notes = phones.iter().zip(&did).filter_map(|(p, d)| Some(format!("{} left the run: {}", p.id(), d.lost.as_ref()?))).collect();
    let tests = queue.into_inner().unwrap_or_else(PoisonError::into_inner).finish("this test never ran: no device was left to run it");
    let mut answer = Run::new(tests, Ending::Completed, None, notes).to_json();
    answer["duration_ms"] = json!(clock.elapsed().as_millis() as u64);
    answer["list_ms"] = json!(list_ms);
    answer["instrumentation"] = json!(req.declared.component());
    answer["devices"] = phones
        .iter()
        .zip(&did)
        .map(|(p, d)| {
            let mut row = json!({"device": p.id(), "tests": d.tests, "runs": d.runs});
            if let Some(why) = &d.lost {
                row["lost"] = json!(why);
            }
            row
        })
        .collect();
    Ok(answer)
}

pub(crate) fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    let mut req = Request::parse(p)?;
    let mut ids: Vec<String> = Vec::new();
    for query in &req.devices {
        let (platform, id) = crate::methods::resolve(s, &json!({"device": query, "platform": "android"}))?;
        if platform != Platform::Android {
            return Err(format!("{query} isn't an Android device"));
        }
        if ids.contains(&id) {
            return Err(format!("`devices` names {id} twice"));
        }
        ids.push(id);
    }
    req.devices = ids;
    let guests = |s: &mut Session, native: bool| -> Result<Vec<Guest>, String> {
        let android = s.android.backend();
        req.devices
            .iter()
            .map(|id| {
                let d = android.device(id)?;
                let adb = if native { d.adb_native() } else { d.adb_stock(android) };
                Ok(Guest { id: id.clone(), adb: adb.map_err(|e| format!("{id}: {e}"))? })
            })
            .collect()
    };
    let go = |s: &mut Session, guests: Vec<Guest>, backend: &str| {
        let clock = Instant::now();
        for id in &req.devices {
            for apk in [&req.app, &req.test] {
                let mut install =
                    json!({"device": id, "platform": "android", "path": apk, "test": true, "grant_all": true, "backend": backend});
                if let Some(owner) = p.get("owner") {
                    install["owner"] = owner.clone();
                }
                crate::methods::call(s, "install", &install)?;
                if crate::progress::call_canceled() {
                    return Err("canceled while installing: no test ran".into());
                }
            }
        }
        let install_ms = clock.elapsed().as_millis() as u64;
        let phones: Vec<&dyn Phone> = guests.iter().map(|g| g as &dyn Phone).collect();
        let mut answer = run(&phones, &req)?;
        answer["install_ms"] = json!(install_ms);
        Ok(answer)
    };
    crate::backend::run(
        "android_test",
        Platform::Android,
        p,
        s,
        |_| None,
        (|s: &mut Session| guests(s, true), |s: &mut Session, g| go(s, g, "native")),
        (|s: &mut Session| guests(s, false), |s: &mut Session, g| go(s, g, "stock")),
    )
}

#[cfg(all(test, unix))]
#[path = "android_test_tests.rs"]
mod tests;
