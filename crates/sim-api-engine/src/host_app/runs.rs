//! Runs of `host_app` that stay (#5838): with `keep` the app goes on after the call that started it, later calls with its
//! `run` do more steps in the same process, `host_app_runs` lists them and `host_app_stop` ends one. Both platforms share
//! this file: what differs is an [`App`] (`host_app.rs`, `host_app_ios.rs`).
//!
//! A run belongs to the process that started it, a server, and is named for it, so that a name an earlier server gave is
//! never another app's. It ends when it is stopped, when no call was about it for its `idle_s`, when its app ends, and with
//! the server: [`stop_all`] waits until no process is left. Of a server that was killed the app ends by itself, as the pipe
//! its steps come through closes ([`emu_hostart::feed`]), and one that doesn't is ended by the next start ([`left`]).
//!
//! A thread of its own minds each run's process. A call that is about a run holds its [`Run`], and the run's folder lives as
//! long as anything does; one call at a time has its turn with the app.

use std::cell::Cell;
use std::collections::VecDeque;
use std::fs::File;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use emu_hostart::feed::{self, Results};
use serde::Deserialize;
use serde_json::{Value, json};
use sim_android::host::Native;
use sim_core::child_wait::Pace;
use sim_core::host_app::Step;
use sim_core::host_app_ios::End;
use sim_core::host_test::Ending;
use sim_core::platform::Platform;
use sim_netshape::Profile;

use crate::host_test::{OUTPUT_SHOWN, WorkDir, tail_text};
use crate::left;
use crate::params::{opt_bool, str_param};
use crate::progress::call_canceled;

pub const METHODS: &[&str] = &["host_app_runs", "host_app_stop"];

/// How many stay at once. Measured with the Playground on an M3 Max (1 January 2027): each takes about 50 MB, and unused 0.1% of a
/// core on host ART and 2 to 3% on iOS, so what this guards against is runs nobody stops.
const MOST: usize = 8;
/// How long a run stays that no call is about, and the most a call may ask for.
const IDLE_S: u64 = 300;
const MAX_IDLE_S: u64 = 3600;
/// The longest a run stays at all.
const LONGEST: Duration = Duration::from_secs(24 * 60 * 60);
/// The deadline its process gets, which the run's own end comes before.
pub(crate) const NEVER: Duration = Duration::from_secs(2 * LONGEST.as_secs());
/// How long an app that said it failed has to end.
const LAST_WORDS: Duration = Duration::from_secs(3);
/// How many runs that ended are remembered, with why.
const REMEMBERED: usize = 32;

/// `host_app`'s parameters that are for a start, and so not for a call about a run.
const OF_A_START: [&str; 19] = [
    "apk",
    "app",
    "from_device",
    "bundle_id",
    "dry_run",
    "activity",
    "grant",
    "animations",
    "strict",
    "sandbox",
    "network",
    "dns",
    "network_shape",
    "install",
    "system_image",
    "runtime",
    "force",
    "keep",
    "idle_s",
];

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How long the call has its run stay unused; none for a run that ends with its call.
pub(crate) fn keep_of(p: &Value) -> Result<Option<Duration>, String> {
    let keep = opt_bool(p, "keep")?.unwrap_or(false);
    let idle = match p.get("idle_s").filter(|v| !v.is_null()) {
        None => IDLE_S,
        Some(_) if !keep => return Err("`idle_s` goes with `keep: true`: it is how long the run stays unused".into()),
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=MAX_IDLE_S).contains(n))
            .ok_or_else(|| format!("`idle_s` is whole seconds from 1 to {MAX_IDLE_S}, not {v}"))?,
    };
    Ok(keep.then(|| Duration::from_secs(idle)))
}

/// What a call about an app wants done, read and checked.
pub(crate) struct Asked {
    /// The steps as given, for the answer.
    pub lines: Vec<String>,
    pub steps: Vec<Step>,
    /// Android: the network in force after each step, when the run shapes one by then.
    pub networks: Vec<Option<Profile>>,
    pub timeout: Duration,
}

/// What a call's answer is made of.
pub(crate) struct Told<'a> {
    pub asked: &'a Asked,
    /// Which of the run's steps the call's first was: its picture is named for it.
    pub first: usize,
    /// Whether this is the call that started the app.
    pub starts: bool,
    /// The app's results, as of a run that had this call's steps alone.
    pub results: String,
    pub ending: Ending,
    pub end: Option<End>,
    /// The process's output and whether earlier output was dropped; empty while it runs.
    pub output: (Vec<u8>, bool),
    pub pid: u32,
    pub elapsed: Duration,
}

/// How an app's process ended.
pub(crate) struct Ended {
    pub ending: Ending,
    pub end: Option<End>,
    pub output: (Vec<u8>, bool),
    /// Why, when it wasn't made to.
    pub why: Option<String>,
}

/// One platform's app, ready to be started.
pub(crate) trait App: Send + Sync {
    fn platform(&self) -> Platform;
    /// For the list: the app's file, and what the run may do.
    fn about(&self) -> Value;
    /// The file the app's process tells in what it does.
    fn results(&self) -> PathBuf;
    /// Reads the steps and the deadline of a call about the running app, whose network is shaped as `now`.
    fn read(&self, p: &Value, now: Option<Profile>) -> Result<Asked, String>;
    /// The run's step `i`, as the app's process reads it.
    fn line(&self, i: usize, step: &Step) -> String;
    /// Runs the app's process, which reads `steps`, until it ends or `over` says so, and leaves none of it.
    fn run(&self, steps: &File, on_start: &(dyn Fn(u32) + Sync), over: &(dyn Fn() -> bool + Sync)) -> Result<Ended, String>;
    fn answer(&self, told: Told<'_>) -> Result<Value, String>;
    /// Removes what step `i` left in the run's folder.
    fn forget(&self, i: usize);
}

/// What a call with its turn has of the app.
struct Turn {
    to: File,
    from: Results,
    /// How many steps the run has been given.
    steps: usize,
    /// The app's own line for its start, once it came, without what stood in: the first answer had that.
    started: Option<String>,
    /// Whether nothing that changes an app stood in so far.
    exact: bool,
    network: Option<Profile>,
}

/// A run that stays.
struct Run {
    id: String,
    app: Box<dyn App>,
    idle: Duration,
    began: Instant,
    /// How many calls are about it now, and when the last one ended.
    calls: AtomicUsize,
    last: Mutex<Instant>,
    /// Why it is to end.
    stop: OnceLock<String>,
    pid: OnceLock<u32>,
    /// What the first answer said of the app: its name and its process.
    named: OnceLock<Value>,
    turn: Mutex<Turn>,
    /// Set once none of its processes is left.
    ended: OnceLock<Result<Ended, String>>,
    /// The run's folder, and the record of its process. The record goes after the folder: one without a folder is harmless, and a
    /// folder without a record stays.
    work: WorkDir,
    record: Mutex<Option<left::Record>>,
}

impl Run {
    fn unused(&self) -> Duration {
        if self.calls.load(Ordering::SeqCst) > 0 { Duration::ZERO } else { lock(&self.last).elapsed() }
    }

    /// Has the run end, for this reason if it had none yet.
    fn end(&self, why: String) {
        let _ = self.stop.set(why);
    }

    /// Whether the run is to end: asked by the thread that minds its process.
    fn over(&self) -> bool {
        if crate::shutdown::shutting_down() {
            self.end(SERVER_STOPPED.into());
        } else if self.unused() > self.idle {
            self.end(format!("no call was about it for {} s", self.idle.as_secs()));
        } else if self.began.elapsed() > LONGEST {
            self.end(format!("it ran for {} hours", LONGEST.as_secs() / 3600));
        }
        self.stop.get().is_some()
    }

    /// Why it ended, once it has.
    fn why(&self, ended: &Result<Ended, String>) -> String {
        let by_itself = || match ended {
            Ok(e) => e.why.clone().unwrap_or_else(|| "the app ended by itself".into()),
            Err(e) => e.clone(),
        };
        self.stop.get().cloned().unwrap_or_else(by_itself)
    }

    /// Waits for this call's turn with the app.
    fn turn(&self, timeout: Duration) -> Result<MutexGuard<'_, Turn>, String> {
        let until = Instant::now() + timeout;
        let pace = Pace::new(Duration::from_millis(20));
        loop {
            match self.turn.try_lock() {
                Ok(turn) => return Ok(turn),
                Err(TryLockError::Poisoned(e)) => return Ok(e.into_inner()),
                Err(TryLockError::WouldBlock) => {}
            }
            if call_canceled() {
                return Err("canceled: host_app was canceled while another call was about the run".into());
            }
            if Instant::now() > until {
                return Err(format!("another call was about run {} for all of the {} s this one may take", self.id, timeout.as_secs()));
            }
            pace.rest();
        }
    }

    /// Does the call's steps in the app, one after the other, and answers. The app has them only now: a call that ends early
    /// leaves none behind.
    fn steps(&self, turn: &mut Turn, asked: &Asked) -> Result<Value, String> {
        let call = Call::new(self, asked.timeout);
        let (first, starts) = (turn.steps, turn.started.is_none());
        let mut text = turn.started.as_ref().map(|l| format!("{l}\n")).unwrap_or_default();
        let mut running = true;
        if starts {
            running = call.wait(&mut turn.from, "started", &mut text).is_some();
            turn.started = text.lines().find(|l| Line::of(l).event == "started").map(without_stood_in);
        }
        let mut done = 0;
        for step in &asked.steps {
            if !running {
                break;
            }
            // One that doesn't get there shows in the wait: the app is ending, or the call's time is up.
            let _ = feed::send(&turn.to, &self.app.line(turn.steps, step), &|| call.over());
            turn.steps += 1;
            let worked = call.wait(&mut turn.from, "step", &mut text);
            running = worked.is_some();
            done += usize::from(running);
            if worked == Some(false) {
                // The rest was written for the screen it should have led to.
                break;
            }
        }
        if let Some(network) = done.checked_sub(1).and_then(|i| asked.networks.get(i)) {
            turn.network.clone_from(network);
        }
        let (ending, end, output) = if running {
            text.push_str("{\"event\":\"done\"}\n");
            (Ending::Completed, Some(End::Exit(0)), (Vec::new(), false))
        } else {
            if call.canceled.get() {
                return Err("canceled: host_app was canceled and the run was ended".into());
            }
            match self.ended.get() {
                Some(Ok(e)) if !call.late.get() => (e.ending.clone(), e.end.clone(), e.output.clone()),
                Some(Ok(e)) => (Ending::TimedOut { secs: asked.timeout.as_secs() }, e.end.clone(), e.output.clone()),
                Some(Err(e)) => return Err(e.clone()),
                None => return Err(format!("run {} was lost", self.id)),
            }
        };
        let pid = self.pid.get().copied().unwrap_or_default();
        let told = Told { asked, first, starts, results: text, ending, end, output, pid, elapsed: call.began.elapsed() };
        let answer = self.app.answer(told);
        (first..turn.steps).for_each(|i| self.app.forget(i));
        let mut v = answer?;
        turn.exact &= v["exact"] == true;
        v["exact"] = json!(turn.exact);
        v["run"] = json!(self.id);
        v["running"] = json!(running);
        v["backend_used"] = json!("native");
        if running {
            v["idle_s"] = json!(self.idle.as_secs());
            // Both are known once it ended.
            if let Some(o) = v.as_object_mut() {
                o.remove("output");
                o.remove("output_truncated");
            }
        } else if let Some(why) = self.stop.get().filter(|_| !call.late.get()) {
            v["error"] = json!(format!("{}: the run was ended: {why}", v["error"].as_str().unwrap_or("it didn't finish")));
        }
        let name = |v: &Value| json!({"package": v["package"], "bundle_id": v["bundle_id"], "pid": v["pid"]});
        self.named.get_or_init(|| name(&v));
        Ok(v)
    }

    fn to_json(&self) -> Value {
        let mut v = self.app.about();
        v["run"] = json!(self.id);
        v["platform"] = json!(self.app.platform().as_str());
        v["pid"] = json!(self.pid.get());
        for (name, of) in self.named.get().and_then(Value::as_object).into_iter().flatten().filter(|(_, of)| !of.is_null()) {
            v[name] = of.clone();
        }
        v["busy"] = json!(self.calls.load(Ordering::SeqCst) > 0);
        v["age_s"] = json!(self.began.elapsed().as_secs());
        v["unused_s"] = json!(self.unused().as_secs());
        v["idle_s"] = json!(self.idle.as_secs());
        v
    }
}

const SERVER_STOPPED: &str = "the server that kept it stopped";

/// The line of the app's start, for the answers after the first.
fn without_stood_in(line: &str) -> String {
    let mut v: Value = serde_json::from_str(line).unwrap_or_default();
    v["stood_in"] = json!([]);
    v.to_string()
}

/// What a line of the app's results is, whichever platform's.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Line {
    event: String,
    ok: bool,
    crashed: bool,
}

impl Line {
    fn of(line: &str) -> Line {
        serde_json::from_str(line).unwrap_or_default()
    }

    /// Whether the app's process ends after it.
    fn is_last(&self) -> bool {
        self.crashed || matches!(self.event.as_str(), "failed" | "refused" | "finished" | "threw" | "unavailable" | "done")
    }
}

/// A call's time with the app.
struct Call<'a> {
    run: &'a Run,
    began: Instant,
    timeout: Duration,
    late: Cell<bool>,
    canceled: Cell<bool>,
    /// When the app said that it was ending.
    dying: Cell<Option<Instant>>,
}

impl<'a> Call<'a> {
    fn new(run: &'a Run, timeout: Duration) -> Call<'a> {
        Call { run, began: Instant::now(), timeout, late: Cell::new(false), canceled: Cell::new(false), dying: Cell::new(None) }
    }

    /// Whether the run has ended. It is made to once the call is canceled or its time is up: what the app was in the middle of
    /// can't be taken back.
    fn over(&self) -> bool {
        if self.run.ended.get().is_some() {
            return true;
        }
        if call_canceled() {
            self.canceled.set(true);
            self.run.end("a call about it was canceled".into());
        } else if self.began.elapsed() > self.timeout {
            self.late.set(true);
            self.run.end(format!("a call about it took longer than its {} s", self.timeout.as_secs()));
        } else if self.dying.get().is_some_and(|since| since.elapsed() > LAST_WORDS) {
            self.run.end("the app failed and didn't end".into());
        }
        false
    }

    /// Waits for the app's next `event` and adds each line until then to `text`: whether that went well, or nothing once the
    /// run has ended.
    fn wait(&self, from: &mut Results, event: &str, text: &mut String) -> Option<bool> {
        let mut seen = None;
        let read = from.until(
            |line| {
                let what = Line::of(&line);
                text.push_str(&line);
                text.push('\n');
                if what.is_last() {
                    self.dying.set(self.dying.get().or_else(|| Some(Instant::now())));
                } else if what.event == event {
                    seen = Some(what.ok || event != "step");
                }
                seen.is_some()
            },
            &mut || self.over(),
        );
        if let Err(e) = read {
            self.run.end(format!("what the app did can't be read: {e}"));
            let pace = Pace::new(Duration::from_millis(5));
            while !self.over() {
                pace.rest();
            }
        }
        seen
    }
}

/// A call about a run: it isn't unused meanwhile.
struct Busy(Arc<Run>);

impl Busy {
    fn new(run: &Arc<Run>) -> Busy {
        run.calls.fetch_add(1, Ordering::SeqCst);
        Busy(run.clone())
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        *lock(&self.0.last) = Instant::now();
        self.0.calls.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A run and the thread that minds its process.
struct Kept {
    run: Arc<Run>,
    thread: JoinHandle<()>,
}

impl Kept {
    /// Ends it, and returns when none of its processes is left.
    fn end(self, why: &str) -> Arc<Run> {
        self.run.end(why.into());
        let _ = self.thread.join();
        self.run
    }
}

/// The runs of one process.
#[derive(Default)]
struct Runs {
    all: Mutex<Vec<Kept>>,
    /// The last that ended, by name, and why.
    ended: Mutex<VecDeque<(String, String)>>,
    started: AtomicU64,
}

static RUNS: LazyLock<Arc<Runs>> = LazyLock::new(Arc::default);

impl Runs {
    /// Starts `app` in `work` and does the call's steps in it. The run is left unless the app ended meanwhile.
    fn start(
        self: &Arc<Runs>,
        app: Box<dyn App>,
        work: WorkDir,
        idle: Duration,
        asked: &Asked,
        network: Option<Profile>,
        records: Option<PathBuf>,
    ) -> Result<Value, String> {
        let (theirs, ours) = feed::pipe().map_err(|e| format!("a pipe for the app: {e}"))?;
        let id = format!("{}-{}", std::process::id(), self.started.fetch_add(1, Ordering::SeqCst) + 1);
        let turn = Turn { to: ours, from: Results::at(app.results()), steps: 0, started: None, exact: true, network };
        let run = Arc::new(Run {
            id,
            app,
            idle,
            began: Instant::now(),
            calls: AtomicUsize::new(0),
            last: Mutex::new(Instant::now()),
            stop: OnceLock::new(),
            pid: OnceLock::new(),
            named: OnceLock::new(),
            turn: Mutex::new(turn),
            ended: OnceLock::new(),
            work,
            record: Mutex::new(None),
        });
        let busy = Busy::new(&run);
        {
            let mut all = lock(&self.all);
            room(&all)?;
            let (runs, of) = (self.clone(), run.clone());
            let thread = std::thread::Builder::new()
                .name("host-app-run".into())
                .spawn(move || runs.mind(&of, &theirs, records))
                .map_err(|e| format!("a thread for the run: {e}"))?;
            all.push(Kept { run: run.clone(), thread });
        }
        let answer = run.steps(&mut lock(&run.turn), asked);
        drop(busy);
        answer
    }

    /// Runs the app until it ends or the run is over.
    fn mind(&self, run: &Run, steps: &File, records: Option<PathBuf>) {
        let started = |pid| {
            let _ = run.pid.set(pid);
            *lock(&run.record) = records.as_deref().and_then(|to| left::record(to, &Native, pid, &[&run.work.0]));
        };
        let ended = std::panic::catch_unwind(AssertUnwindSafe(|| run.app.run(steps, &started, &|| run.over())))
            .unwrap_or_else(|_| Err("the thread that minds the run failed".into()));
        let why = run.why(&ended);
        // Before anybody hears that it ended: a call after that finds no run, and why.
        lock(&self.all).retain(|k| k.run.id != run.id);
        let mut last = lock(&self.ended);
        last.push_back((run.id.clone(), why));
        if last.len() > REMEMBERED {
            last.pop_front();
        }
        drop(last);
        let _ = run.ended.set(ended);
    }

    /// The run called `id`, kept from ending unused while the answer is held.
    fn find(&self, id: &str) -> Result<Busy, String> {
        let found = lock(&self.all).iter().find(|k| k.run.id == id).map(|k| Busy::new(&k.run));
        found.ok_or_else(|| self.none(id))
    }

    fn none(&self, id: &str) -> String {
        match lock(&self.ended).iter().find(|(ended, _)| ended == id) {
            Some((_, why)) => format!("run {id} has ended: {why}. Start the app again with `keep: true`"),
            None => format!("no run {id} here: `host_app_runs` lists them, and a run ends with the server that started it"),
        }
    }

    fn act(&self, id: &str, p: &Value) -> Result<Value, String> {
        if let Some(name) = OF_A_START.iter().find(|n| !p[**n].is_null()) {
            return Err(format!("`{name}` is for starting an app, and `run` names one that runs: it takes `steps` and `timeout_s`"));
        }
        if str_param(p, "backend") == Some("stock") {
            return Err("host_app has no stock path, and a run was started by the native one".into());
        }
        let timeout = super::timeout_of(p)?;
        let busy = self.find(id)?;
        let run = &busy.0;
        let mut turn = run.turn(timeout)?;
        if run.ended.get().is_some() {
            return Err(self.none(id));
        }
        let asked = run.app.read(p, turn.network.clone())?;
        run.steps(&mut turn, &asked)
    }

    fn list(&self) -> Value {
        let all: Vec<Value> = lock(&self.all).iter().map(|k| k.run.to_json()).collect();
        json!({"runs": all, "most": MOST})
    }

    fn stop(&self, id: &str) -> Result<Value, String> {
        let kept = {
            let mut all = lock(&self.all);
            all.iter().position(|k| k.run.id == id).map(|i| all.remove(i))
        };
        let run = kept.ok_or_else(|| self.none(id))?.end("host_app_stop ended it");
        let mut v = json!({"run": id, "platform": run.app.platform().as_str(), "stopped": true});
        if let Some(Ok(e)) = run.ended.get() {
            v["output"] = json!(tail_text(&e.output.0));
            v["output_truncated"] = json!(e.output.1 || e.output.0.len() > OUTPUT_SHOWN);
        }
        Ok(v)
    }

    fn stop_all(&self) {
        let all = std::mem::take(&mut *lock(&self.all));
        // All at once: each takes a moment to go.
        all.iter().for_each(|k| k.run.end(SERVER_STOPPED.into()));
        for kept in all {
            kept.end(SERVER_STOPPED);
        }
    }
}

fn room(all: &[Kept]) -> Result<(), String> {
    if all.len() < MOST {
        return Ok(());
    }
    let names: Vec<&str> = all.iter().map(|k| k.run.id.as_str()).collect();
    Err(format!("{MOST} runs stay already, the most at once: {}. `host_app_stop` ends one", names.join(", ")))
}

/// Refuses a run that couldn't stay, before anything is made ready for it.
pub(crate) fn check(p: &Value) -> Result<(), String> {
    if keep_of(p)?.is_none() {
        return Ok(());
    }
    if !crate::long_lived() {
        return Err("`keep` needs a server to keep the run in: start `simee serve`, or use `simee mcp`".into());
    }
    room(&lock(&RUNS.all))
}

/// Starts `app` and keeps it, unused for `idle` at the most; `records` is where its process is written down.
pub(crate) fn start(
    app: Box<dyn App>,
    work: WorkDir,
    idle: Duration,
    asked: &Asked,
    network: Option<Profile>,
    records: Option<PathBuf>,
) -> Result<Value, String> {
    RUNS.start(app, work, idle, asked, network, records)
}

/// `host_app` with `run`: steps in an app that runs.
pub fn act(p: &Value) -> Result<Value, String> {
    RUNS.act(str_param(p, "run").ok_or("`run` is a run's name, as the answer that started it has it")?, p)
}

pub fn call(method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "host_app_runs" => Ok(RUNS.list()),
        _ => RUNS.stop(str_param(p, "run").filter(|r| !r.is_empty()).ok_or("`host_app_stop` needs `run`, which `host_app_runs` lists")?),
    }
}

/// Ends every run, and returns when none of their processes is left.
pub fn stop_all() {
    RUNS.stop_all();
}

#[cfg(all(test, unix))]
#[path = "runs_tests.rs"]
mod tests;
