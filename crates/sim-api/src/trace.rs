//! On-demand system traces (#668): `trace_start`, `trace_stop`, `trace` (both in one call) and
//! `traces`. Android records with the device's own `perfetto` (`sim_android::perfetto`, over
//! simee's adb client or the `adb` binary), an iOS simulator with the host's `xcrun xctrace`
//! ([`crate::xctrace::Recording`]). `sim_trace::capture` and `sim_trace::xctrace` hold the
//! templates, their refusals and the summaries.
//!
//! A trace outlives the call that starts it, so each has a thread of its own that owns its
//! recorder from the start to the end: it starts it, waits for a stop or the time limit, and
//! writes the finished trace as a record of the performance store (`kind: trace`), whose id is the
//! trace's. Every other party (a call, a closing session, a shutdown) only sets what it asks of
//! that thread and waits, so a trace asked to go while it is still starting has one owner that
//! knows what was started. The recorder has the time limit too: should this process be killed, the
//! device's `perfetto` or the host's `xctrace` still ends by itself.

use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_android::apps::Adb;
use sim_core::perf::record::{Manifest, Records};
use sim_core::perf::store::{Store, wall_ms};
use sim_core::platform::Platform;
use sim_trace::capture::{self, Summary, What};
use sim_trace::xctrace::{self as xc, IosTemplate, Target, Template};

use crate::call_canceled;
use crate::methods::{ios_device_exists, ios_state_id};
use crate::params::{need_str, str_param, strings};
use crate::session::Session;
use crate::table::resolve;
use crate::xctrace::Xctrace;

pub(crate) const METHODS: [&str; 4] = ["trace", "trace_start", "trace_stop", "traces"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// The largest trace a summary reads: the reader holds it whole.
const MAX_SUMMARY_BYTES: u64 = 256 << 20;
/// The largest launch table read.
const MAX_TABLE_BYTES: u64 = 64 << 20;
/// How long a shutdown or a closing session waits for its traces' recorders to be gone.
const DISCARD: Duration = Duration::from_secs(30);
/// How often a waiting call looks at whether it was canceled.
const TICK: Duration = Duration::from_millis(100);
/// How many finished traces' answers are kept for a later `trace_stop`: the only place a trace that
/// failed at its time limit says why.
const KEPT: usize = 32;
const DISCARDED: &str = "the trace was discarded before it finished (the call was canceled, its session closed or the server stopped)";

/// What a call records, read before any device is asked.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Options {
    what: What,
    app: Option<String>,
    /// Android's; Instruments sizes its own.
    buffer_mb: Option<u32>,
    seconds: f64,
}

impl Options {
    fn template(&self) -> Option<Template> {
        match self.what {
            What::Template(t) => Some(t),
            What::Categories(_) => None,
        }
    }
}

/// The options of `trace_start` (`max_s`, optional) and `trace` (`duration_s`).
pub(crate) fn options(method: &str, platform: Platform, p: &Value) -> Result<Options, String> {
    let app = str_param(p, "bundle_id").map(str::to_owned);
    let given = |key: &str| p.get(key).is_some_and(|v| !v.is_null());
    let what = match (str_param(p, "template"), given("categories")) {
        (Some(_), true) => return Err("give `template` or `categories`, not both".into()),
        (None, true) if platform == Platform::Ios => {
            return Err("`categories` are Android's atrace categories: on iOS give `template`".into());
        }
        (None, true) => capture::categories(strings(p, "categories"), app.as_deref())?,
        (name, false) => What::Template(capture::template(name.unwrap_or("system"))?),
    };
    if let (What::Template(t @ (Template::AppLaunch | Template::Allocations)), None) = (&what, &app) {
        return Err(format!("give `bundle_id`: the `{}` template records one app", t.name()));
    }
    let (key, asked) = match method {
        "trace" => ("duration_s", Some(crate::params::need_f64(p, "duration_s")?)),
        _ => ("max_s", crate::perf::opt_f64(p, "max_s")?),
    };
    if let Some(s) = asked.filter(|s| !(*s > 0.0 && *s <= capture::MAX_SECONDS)) {
        return Err(format!("`{key}` is more than 0 and at most {} seconds (it is {s})", capture::MAX_SECONDS));
    }
    let mut seconds = asked.unwrap_or(capture::DEFAULT_SECONDS);
    let buffer_mb = match platform {
        Platform::Android => {
            if let Some(app) = &app {
                sim_android::apps::package_name(app)?;
            }
            let mb = crate::perf::opt_i64(p, "buffer_mb")?.unwrap_or(i64::from(what.buffer_mb()));
            let mb = u32::try_from(mb).ok().filter(|mb| (1..=capture::MAX_BUFFER_MB).contains(mb));
            Some(mb.ok_or_else(|| format!("`buffer_mb` is from 1 to {}", capture::MAX_BUFFER_MB))?)
        }
        Platform::Ios if given("buffer_mb") => return Err("`buffer_mb` is Android's: Instruments sizes its own buffers".into()),
        Platform::Ios => {
            if let What::Template(t) = what {
                let ios = xc::ios_template(t)?;
                let cap = xc::ios_max_seconds(ios, u64::MAX) as f64;
                if asked.is_some_and(|s| s > cap) {
                    return Err(format!(
                        "`{key}` is at most {cap} for `{}` on iOS: Instruments' {} writes about {} MB a second there",
                        t.name(),
                        ios.template,
                        ios.mb_per_second
                    ));
                }
                seconds = seconds.min(cap);
            }
            None
        }
    };
    Ok(Options { what, app, buffer_mb, seconds })
}

/// One trace, as its thread and its recorder see it.
#[derive(Clone, Debug)]
struct Task {
    id: String,
    device: String,
    platform: Platform,
    options: Options,
    /// The path that records it: `native` or `stock`.
    backend: &'static str,
}

impl Task {
    fn new(device: &str, platform: Platform, options: Options, backend: &'static str) -> Task {
        Task { id: Records::new_id("trace", wall_ms()), device: device.to_owned(), platform, options, backend }
    }

    fn limit(&self) -> Duration {
        Duration::from_secs_f64(self.options.seconds)
    }

    /// What was asked for, as every answer about the trace says it.
    fn asked(&self) -> Value {
        let mut v = json!({"max_s": self.options.seconds, "backend_used": self.backend});
        match &self.options.what {
            What::Template(t) => v["template"] = json!(t.name()),
            What::Categories(names) => v["categories"] = json!(names),
        }
        if let Some(mb) = self.options.buffer_mb {
            v["buffer_mb"] = json!(mb);
        }
        v
    }
}

/// A finished trace: its file is written.
struct Finished {
    tool_version: Option<String>,
    summary: Summary,
}

/// What records a trace. `canceled` turns true when the trace is to be thrown away.
trait Recorder: Send {
    /// The artifact: its tool, format, file name and what opens it.
    fn artifact(&self) -> (&'static str, &'static str, &'static str, &'static str);
    /// Starts recording; when it began.
    fn begin(&mut self, task: &Task, output: &Path, canceled: &dyn Fn() -> bool) -> Result<Instant, String>;
    /// Ends the recording and writes `output`.
    fn finish(&mut self, task: &Task, output: &Path, canceled: &dyn Fn() -> bool) -> Result<Finished, String>;
    /// Leaves nothing running, whatever `begin` and `finish` came to.
    fn discard(&mut self, task: &Task);
}

/// The device's `perfetto`.
struct Perfetto {
    adb: Adb,
    recording: Option<sim_android::perfetto::Recording>,
    /// The app's process when the trace began.
    pid: Option<u32>,
    /// The display's refresh rate, what the frames are judged against.
    refresh_hz: f64,
}

impl Recorder for Perfetto {
    fn artifact(&self) -> (&'static str, &'static str, &'static str, &'static str) {
        ("perfetto", "perfetto-trace", "trace.perfetto-trace", "perfetto")
    }

    fn begin(&mut self, task: &Task, _: &Path, canceled: &dyn Fn() -> bool) -> Result<Instant, String> {
        let o = &task.options;
        let buffer = o.buffer_mb.unwrap_or_else(|| o.what.buffer_mb());
        let limit_ms = (task.limit().as_millis() as u64).max(1);
        let config = capture::perfetto_config(&o.what, o.app.as_deref(), buffer, limit_ms);
        self.recording = Some(self.adb.perfetto_start(&task.id, &config)?);
        let began = Instant::now();
        if let Some(app) = &o.app {
            self.pid = if o.template() == Some(Template::AppLaunch) && !canceled() {
                self.adb.launch(app, true)?.pid
            } else {
                self.adb.pid(app)?
            };
        }
        Ok(began)
    }

    fn finish(&mut self, task: &Task, output: &Path, _: &dyn Fn() -> bool) -> Result<Finished, String> {
        let recording = self.recording.as_ref().ok_or("the trace wasn't started")?;
        // An app launched (again) while the trace ran is read by its new process.
        let app = task.options.app.as_deref();
        let pid = app.and_then(|a| self.adb.pid(a).ok().flatten()).or(self.pid);
        let bytes = self.adb.perfetto_stop(&task.id, recording, output)?;
        let tool_version = recording.version.as_deref().map(|v| v.trim_start_matches("Perfetto ").to_owned());
        self.recording = None;
        let summary = if bytes > MAX_SUMMARY_BYTES {
            Summary::none(format!("the trace is {} MiB, over the {} MiB a summary reads", bytes >> 20, MAX_SUMMARY_BYTES >> 20))
        } else {
            let read =
                std::fs::read(output).map_err(|e| e.to_string()).and_then(|b| sim_trace::perfetto::read(&b).map_err(|e| e.to_string()));
            match (read, app, pid) {
                (Err(e), ..) => Summary::none(format!("the trace can't be read: {e}")),
                (Ok(_), Some(app), None) => Summary::none(format!("{app} wasn't running, so none of the trace is its own")),
                (Ok(trace), ..) => capture::perfetto_summary(&task.options.what, &trace, pid, self.refresh_hz),
            }
        };
        Ok(Finished { tool_version, summary })
    }

    fn discard(&mut self, task: &Task) {
        if let Some(recording) = self.recording.take() {
            // A device that is gone took its recorder along; one that isn't ends it at its limit.
            let _ = self.adb.perfetto_discard(&task.id, Some(recording.pid));
        }
    }
}

/// What `xctrace` records.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code, reason = "xctrace runs on a Mac"))]
pub(crate) enum Subject {
    Everything,
    Pid(i32),
    /// The app's `.app` bundle, to launch.
    Launch(PathBuf),
}

/// The host's `xctrace`.
struct Instruments {
    tool: Xctrace,
    version: Option<xc::Version>,
    template: IosTemplate,
    subject: Subject,
    recording: Option<crate::xctrace::Recording>,
}

impl Instruments {
    fn log(output: &Path) -> PathBuf {
        output.with_file_name("xctrace.log")
    }

    fn summary(&self, task: &Task, output: &Path) -> Result<Summary, String> {
        match task.options.template() {
            Some(Template::Allocations) => Ok(Summary::none("Instruments shows the allocations: `perf_record_open` opens the trace there")),
            Some(Template::AppLaunch) => {
                let xml = self.tool.export_bounded(output, capture::LIFE_CYCLE, MAX_TABLE_BYTES)?;
                let table = xc::tables(&xml)?.into_iter().find(|t| t.schema == capture::LIFE_CYCLE);
                Ok(table.map_or_else(|| Summary::none("the trace has no table of launch phases"), |t| capture::launch_summary(&t)))
            }
            _ => self.tool.export_to(output, sim_trace::xctrace_profile::TIME_PROFILE, |xml| {
                let file = std::fs::File::open(xml).map_err(|e| format!("{}: {e}", xml.display()))?;
                sim_trace::xctrace_stream::time_profile_leaves(std::io::BufReader::new(file), capture::TOP).map(capture::profile_summary)
            }),
        }
    }
}

impl Recorder for Instruments {
    fn artifact(&self) -> (&'static str, &'static str, &'static str, &'static str) {
        ("xctrace", "xctrace", "trace.trace", "instruments")
    }

    fn begin(&mut self, task: &Task, output: &Path, canceled: &dyn Fn() -> bool) -> Result<Instant, String> {
        let bundle = match &self.subject {
            Subject::Launch(app) => app.display().to_string(),
            _ => String::new(),
        };
        let target = match self.subject {
            Subject::Everything => Target::AllProcesses,
            Subject::Pid(pid) => Target::Attach(pid),
            Subject::Launch(_) => Target::Launch(&bundle),
        };
        let limit = task.limit();
        let limit_ms = (limit.as_millis() as u64).max(1);
        let args = xc::template_record_args(self.template, &task.device, target, limit_ms, &output.display().to_string());
        self.recording = Some(self.tool.start(&args, limit, &Self::log(output), canceled)?);
        Ok(Instant::now())
    }

    fn finish(&mut self, task: &Task, output: &Path, canceled: &dyn Fn() -> bool) -> Result<Finished, String> {
        let complaint = self.recording.take().ok_or("the trace wasn't started")?.finish(output, canceled)?;
        let mut summary = self.summary(task, output).unwrap_or_else(Summary::none);
        if summary.functions.is_some() && self.subject == Subject::Everything {
            summary.limits.push("functions are every recorded process's: no app was named".into());
        }
        summary.limits.extend(complaint);
        let _ = std::fs::remove_file(Self::log(output));
        Ok(Finished { tool_version: self.version.map(|v| format!("{}.{}", v.major, v.minor)), summary })
    }

    fn discard(&mut self, _: &Task) {
        self.recording = None;
    }
}

/// What a trace's thread was asked for, later ones winning.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Ask {
    Run,
    Stop,
    Discard,
}

struct Live {
    task: Task,
    state: &'static str,
    started_ms: Option<i64>,
    ask: Ask,
}

impl Live {
    fn row(&self) -> Value {
        let mut v = self.task.asked();
        v["trace_id"] = json!(self.task.id);
        v["device"] = json!(self.task.device);
        v["platform"] = json!(self.task.platform);
        v["app"] = json!(self.task.options.app);
        v["state"] = json!(self.state);
        v["started_ms"] = json!(self.started_ms);
        v
    }
}

#[derive(Default)]
struct State {
    live: Vec<Live>,
    done: VecDeque<(String, Result<Value, String>)>,
    closed: bool,
}

impl State {
    fn find(&mut self, id: &str) -> Option<&mut Live> {
        self.live.iter_mut().find(|l| l.task.id == id)
    }

    fn outcome(&self, id: &str) -> Option<Result<Value, String>> {
        self.done.iter().find(|(d, _)| d == id).map(|(_, r)| r.clone())
    }
}

/// This process's traces.
#[derive(Default)]
struct Registry {
    state: Mutex<State>,
    changed: Condvar,
}

static TRACES: LazyLock<Arc<Registry>> = LazyLock::new(Arc::default);

impl Registry {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>, limit: Duration) -> MutexGuard<'a, State> {
        self.changed.wait_timeout(state, limit).unwrap_or_else(|p| p.into_inner()).0
    }

    /// Asks `ask` of every live trace `which` picks.
    fn ask(&self, ask: Ask, which: impl Fn(&Task) -> bool) {
        for live in self.lock().live.iter_mut().filter(|l| which(&l.task)) {
            live.ask = live.ask.max(ask);
        }
        self.changed.notify_all();
    }

    /// Starts `task` and returns once it records: its row.
    fn start(self: &Arc<Self>, store: Store, task: Task, recorder: Box<dyn Recorder>) -> Result<Value, String> {
        let (id, asked) = (task.id.clone(), task.clone());
        {
            let mut state = self.lock();
            if state.closed {
                return Err("simee is shutting down".into());
            }
            if let Some(other) = state.live.iter().find(|l| l.task.device == task.device) {
                return Err(format!(
                    "trace {} is already recording on {}: end it first (`trace_stop`), one trace per device at a time",
                    other.task.id, task.device
                ));
            }
            state.live.push(Live { task: task.clone(), state: "starting", started_ms: None, ask: Ask::Run });
        }
        let registry = self.clone();
        let spawned = std::thread::Builder::new().name("simee-trace".into()).spawn(move || registry.run(&store, &task, recorder));
        if let Err(e) = spawned {
            self.lock().live.retain(|l| l.task.id != id);
            return Err(format!("starting the trace's thread: {e}"));
        }
        let mut state = self.lock();
        loop {
            match state.find(&id) {
                Some(live) if live.state != "starting" => return Ok(live.row()),
                Some(live) if call_canceled() => {
                    live.ask = Ask::Discard;
                    self.changed.notify_all();
                }
                Some(_) => {}
                // Over already: it failed to start, or ended at a very short limit.
                None => {
                    let record = state.outcome(&id).unwrap_or_else(|| Err(DISCARDED.into()))?;
                    return Ok(Live { task: asked, state: "saved", started_ms: record["t0"].as_i64(), ask: Ask::Stop }.row());
                }
            }
            state = self.wait(state, TICK);
        }
    }

    /// Waits for a trace to end: its record. A canceled call discards it (`own`) or leaves it to finish.
    fn finished(&self, id: &str, own: bool) -> Option<Result<Value, String>> {
        let mut state = self.lock();
        loop {
            if let Some(outcome) = state.outcome(id) {
                return Some(outcome);
            }
            let live = state.find(id)?;
            if call_canceled() {
                if !own {
                    return Some(Err(format!("the call was canceled while trace {id} was being saved: `perf_record` finds it later")));
                }
                live.ask = Ask::Discard;
                self.changed.notify_all();
            }
            state = self.wait(state, TICK);
        }
    }

    /// A trace's whole life, on its own thread.
    fn run(&self, store: &Store, task: &Task, mut recorder: Box<dyn Recorder>) {
        let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| self.record(store, task, &mut *recorder)))
            .unwrap_or_else(|_| Err("the trace's thread panicked".into()));
        if outcome.is_err() {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| recorder.discard(task)));
            if let Ok(dir) = store.records().dir(&task.device, &task.id) {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
        let mut state = self.lock();
        state.live.retain(|l| l.task.id != task.id);
        state.done.push_back((task.id.clone(), outcome));
        while state.done.len() > KEPT {
            state.done.pop_front();
        }
        drop(state);
        self.changed.notify_all();
    }

    fn record(&self, store: &Store, task: &Task, recorder: &mut dyn Recorder) -> Result<Value, String> {
        let canceled = || self.lock().find(&task.id).is_none_or(|l| l.ask == Ask::Discard);
        let (tool, format, file, open_with) = recorder.artifact();
        let output = store.records().create_dir(&task.device, &task.id).map_err(|e| format!("the performance store: {e}"))?.join(file);
        if canceled() {
            return Err(DISCARDED.into());
        }
        let t0 = wall_ms();
        let began = recorder.begin(task, &output, &canceled)?;
        let ended = self.until_asked(task, t0, began + task.limit())?;
        let t1 = wall_ms().max(t0);
        let done = recorder.finish(task, &output, &canceled)?;
        if canceled() {
            return Err(DISCARDED.into());
        }
        let mut summary = task.asked();
        summary["ended"] = json!(ended);
        if let (Value::Object(all), Value::Object(found)) = (&mut summary, serde_json::to_value(&done.summary).map_err(|e| e.to_string())?)
        {
            all.extend(found);
        }
        let manifest = Manifest {
            id: task.id.clone(),
            kind: "trace".into(),
            device: task.device.clone(),
            platform: task.platform,
            app: task.options.app.clone(),
            t0,
            t1,
            tool: tool.into(),
            tool_version: done.tool_version,
            format: format.into(),
            bytes: 0,
            path: file.into(),
            open_with: Some(open_with.into()),
            summary,
        };
        let manifest = store.commit_record(manifest).map_err(|e| format!("keeping the trace: {e}"))?;
        crate::record::auto_attach(store.root(), &manifest);
        Ok(crate::perf::record_json(store, &manifest))
    }

    /// Marks the trace as recording and waits for a stop or `deadline`: which ended it.
    fn until_asked(&self, task: &Task, t0: i64, deadline: Instant) -> Result<&'static str, String> {
        let mut state = self.lock();
        loop {
            let live = state.find(&task.id).ok_or(DISCARDED)?;
            // Before it says "recording": a call that canceled the start is waiting for that.
            if live.ask == Ask::Discard {
                return Err(DISCARDED.into());
            }
            live.started_ms = Some(t0);
            live.state = "recording";
            let left = deadline.saturating_duration_since(Instant::now());
            let ended = match live.ask {
                Ask::Discard | Ask::Stop => Some("stopped"),
                Ask::Run => left.is_zero().then_some("time_limit"),
            };
            if let Some(ended) = ended {
                live.state = "saving";
                self.changed.notify_all();
                return Ok(ended);
            }
            self.changed.notify_all();
            state = self.wait(state, left);
        }
    }

    /// `trace_stop`: ends the trace and answers its record; one that ended already answers the same.
    fn stop(&self, store: &Store, id: &str) -> Result<Value, String> {
        self.ask(Ask::Stop, |t| t.id == id);
        if let Some(outcome) = self.finished(id, false) {
            return outcome;
        }
        match store.records().get(id).map_err(|e| format!("the performance store: {e}"))? {
            Some(m) if m.kind == "trace" => Ok(crate::perf::record_json(store, &m)),
            _ => Err(format!("no trace `{id}`: `traces` lists the ones recording, `perf_records` the finished ones")),
        }
    }

    fn list(&self, device: Option<&str>) -> Value {
        json!({"traces": self.lock().live.iter().filter(|l| device.is_none_or(|d| d == l.task.device)).map(Live::row).collect::<Vec<_>>()})
    }

    /// Discards the traces `which` picks and waits until their recorders are gone.
    fn discard(&self, which: impl Fn(&Task) -> bool) {
        self.ask(Ask::Discard, &which);
        let deadline = Instant::now() + DISCARD;
        let mut state = self.lock();
        while state.live.iter().any(|l| which(&l.task)) && Instant::now() < deadline {
            state = self.wait(state, TICK);
        }
    }

    /// [`Registry::discard`] of every trace, and no more are started.
    fn close(&self) {
        self.lock().closed = true;
        self.discard(|_| true);
    }
}

/// Ends every trace of this process before it exits, and starts no more: no `perfetto` is left on a
/// device and no `xctrace` on the host. What they recorded is not kept.
pub(crate) fn stop_all() {
    TRACES.close();
}

/// Ends the traces on `device`, whose session is closing.
pub(crate) fn end_device(device: &str) {
    TRACES.discard(|t| t.device == device);
}

pub(crate) fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "traces" => {
            let device = match str_param(p, "device") {
                Some(_) => Some(target(s, p)?.1),
                None => None,
            };
            Ok(TRACES.list(device.as_deref()))
        }
        "trace_stop" => TRACES.stop(&crate::perf::host_store()?, need_str(p, "trace_id")?),
        _ => {
            let (platform, udid) = target(s, p)?;
            let store = crate::perf::host_store()?;
            match platform {
                Platform::Android => {
                    let p = crate::params::package_alias(p)?;
                    android(&TRACES, store, s.android.backend(), &udid, method, &p).map_err(|e| crate::params::bundle_id_hint(e, &p))
                }
                Platform::Ios => ios(&TRACES, store, s, &udid, method, p),
            }
        }
    }
}

fn target(s: &mut Session, p: &Value) -> Result<(Platform, String), String> {
    let (platform, udid) = resolve(s, p)?;
    ios_device_exists(s, platform, str_param(p, "device").unwrap_or("booted"))?;
    let udid = ios_state_id(s, platform, &udid)?;
    Ok((platform, udid))
}

/// `trace_start`, or with `trace` the whole of it.
fn go(traces: &Arc<Registry>, store: Store, method: &str, task: Task, recorder: Box<dyn Recorder>) -> Result<Value, String> {
    let id = task.id.clone();
    let started = traces.start(store, task, recorder)?;
    if method == "trace_start" {
        return Ok(started);
    }
    traces.finished(&id, true).unwrap_or_else(|| Err(DISCARDED.into()))
}

fn android(
    traces: &Arc<Registry>,
    store: Store,
    android: &sim_android::Android,
    udid: &str,
    method: &str,
    p: &Value,
) -> Result<Value, String> {
    let o = options(method, Platform::Android, p)?;
    let d = android.device(udid)?;
    let act = |adb: Adb, backend| {
        let task = Task::new(udid, Platform::Android, o.clone(), backend);
        go(
            traces,
            store.clone(),
            method,
            task,
            Box::new(Perfetto {
                adb,
                recording: None,
                pid: None,
                refresh_hz: d.refresh_hz().unwrap_or(sim_trace::frames::DEFAULT_VSYNC_HZ),
            }),
        )
    };
    crate::backend::run(
        method,
        Platform::Android,
        p,
        &mut (),
        |_| None,
        (|_: &mut ()| d.adb_native(), |_: &mut (), adb| act(adb, "native")),
        (|_: &mut ()| d.adb_stock(android), |_: &mut (), adb| act(adb, "stock")),
    )
}

fn ios(traces: &Arc<Registry>, store: Store, s: &mut Session, udid: &str, method: &str, p: &Value) -> Result<Value, String> {
    let o = options(method, Platform::Ios, p)?;
    let template = xc::ios_template(o.template().ok_or("give `template`")?)?;
    let mut p = p.clone();
    p["device"] = json!(udid);
    let tool = Xctrace::default();
    crate::backend::run(
        method,
        Platform::Ios,
        &p,
        &mut s.ios,
        |_| None,
        (
            |_: &mut crate::ios::Session| Err::<(), String>("only Instruments records an iOS trace".into()),
            |_: &mut crate::ios::Session, ()| Err("only Instruments records an iOS trace".into()),
        ),
        (
            |ios: &mut crate::ios::Session| {
                let (runtime, default_set) = crate::ios::trace_device(ios, &p)?;
                let version = tool.version();
                match xc::unsupported(version, xc::runtime_version(&runtime), default_set) {
                    Some(why) => Err(why.to_owned()),
                    None => Ok(version),
                }
            },
            |ios: &mut crate::ios::Session, version| {
                let subject = crate::ios::trace_subject(ios, &p, template.launches)?;
                let recorder = Instruments { tool: tool.clone(), version, template, subject, recording: None };
                go(traces, store, method, Task::new(udid, Platform::Ios, o, "stock"), Box::new(recorder))
            },
        ),
    )
}

#[cfg(all(test, unix))]
#[path = "trace_tests.rs"]
mod tests;
