//! `plan_run`, `plan_status` and `plan_cancel` (#3339): an AutoMobile plan run on one device by
//! `sim_plan`'s executor, each step's calls going through the method table as a client's own.
//!
//! - `plan_run` parses and maps the plan, then runs it to its end (it is in `tools::LONG_RUNNING`,
//!   so MCP runs it as a task). `run` names the run, so another connection can `plan_cancel` it
//!   while it runs; a run with no name gets one.
//! - The record is kept in memory (the last [`KEEP`] runs of this process) and in
//!   `<state dir>/broker/plans/<run>/record.json`, with each failure capture beside it
//!   (`step-<n>.capture.json`): the design's artifact path (docs/design/session-broker.md
//!   "Storage"). When #2461's broker store lands, its `plan_runs` table replaces the in-memory
//!   index; the files stay the artifacts.
//! - `plan_cancel` reaches a run in another process through a `cancel` file beside its
//!   `record.json`; the executor checks it between steps and inside a `waitFor`'s poll loop, which
//!   ends the run `canceled` at once instead of polling to its timeout.
//! - A record file whose run isn't live in this process reads as `interrupted`, and is never
//!   resumed: plans aren't idempotent (the design's "Crash recovery"). Its status is written with
//!   [`outcome_name`], the same names `sim_plan`'s [`Outcome`] has.
//! - Each step's duration goes to the perf store as one series per run, `plan.<run>.step_ms`.
//! - The step port is the dispatcher ([`Dispatch`]), so the lease gate applies to a step as to any
//!   call. `plan_run` carries `owner` into every step.
//! - A step that names an element (`tapOn`, `waitFor`, a swipe's container, `highlight`) is resolved
//!   against a fresh `observe` by `sim_core::selector`'s resolver, AutoMobile's rules (#4459, #4456):
//!   exact text first, then case-insensitive contains, `match: regex`, ranked candidates, a tap on
//!   the clickable owner, nodes off screen skipped. `exact: true` brings back the old lookup of
//!   every selector: the first node whose own text or id equals it, case-sensitively, with no
//!   ranking and no promotion.
//!
//! - A swipe or scroll with `lookFor` (#4461) is `sim_core::selector::scroll_search`: swipes across
//!   the scroll container until the element shows, the same way on both platforms. The search reads
//!   this run's clock for `maxTime` and its cancel flag between swipes, as a `waitFor` does.
//! - A `tapOn` with `preTapStability` (#4561, Android) reads the element again until two reads agree on
//!   its bounds before it taps: `sim_core::selector::stable_tap`, under this run's cancel and clock.
//!
//! Limits, until their issues: a step naming a plan `device` label has no port (a plan runs on the
//! one device the call names).

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use sim_core::a11y::wire::ObserveFrame;
use sim_core::perf::store::Store;
use sim_core::platform::Platform;
use sim_core::selector as lookup;
use sim_core::selector::scroll_search::{self, Direction, Ended, Limits, Move, Surface};
use sim_core::selector::{Intent, Query, stable_tap};
use sim_plan::plan::run::{Capture, Clock, Outcome, PortError, Ports, RunOptions, RunRecord, Searched, StepPort, StepStatus, run};
use sim_plan::plan::{DeviceFacts, MappedStep, Plan, PlanPlatform, Resolve, Step, Target};

use crate::act_around::Found;
use crate::by_selector::{self, Goal, SWIPE_TRAVEL, pick};
use crate::methods::Session;
use crate::params::str_param;
use crate::reader_press::{self, Aim, Takes, with_aim};

pub(crate) const METHODS: &[&str] = &["plan_run", "plan_status", "plan_cancel"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// Finished runs kept in memory.
const KEEP: usize = 64;
/// Pause between two polls of `observe` for a `waitFor`.
const POLL_MS: u64 = 250;
/// The longest run id.
const MAX_RUN_ID: usize = 48;

/// What a step's calls are sent through: the method table of one process, or a test's fake.
pub(crate) trait Dispatch {
    fn call(&mut self, method: &str, args: &Value) -> Result<Value, String>;

    /// The platform of the device the calls address, when it can be told.
    fn platform(&mut self) -> Option<PlanPlatform>;

    /// What `when:` and `requires:` can ask of the device `id`: the platform, and what the device
    /// list says of the rest.
    fn facts(&mut self, _id: &str) -> DeviceFacts {
        DeviceFacts { platform: self.platform(), ..DeviceFacts::default() }
    }
}

pub(crate) struct Live<'s> {
    session: &'s mut Session,
    device: Value,
}

impl<'s> Live<'s> {
    pub(crate) fn new(session: &'s mut Session, device: Value) -> Self {
        Live { session, device }
    }
}

impl Dispatch for Live<'_> {
    fn call(&mut self, method: &str, args: &Value) -> Result<Value, String> {
        crate::methods::call(self.session, method, args)
    }

    fn platform(&mut self) -> Option<PlanPlatform> {
        match crate::methods::resolve(self.session, &self.device) {
            Ok((Platform::Android, _)) => Some(PlanPlatform::Android),
            Ok((Platform::Ios, _)) => Some(PlanPlatform::Ios),
            Err(_) => None,
        }
    }

    fn facts(&mut self, id: &str) -> DeviceFacts {
        let platform = self.platform();
        let rows = self.call("devices", &json!({"brief": true})).unwrap_or(Value::Null);
        match rows.as_array().and_then(|a| a.iter().find(|d| d["udid"] == id)) {
            Some(row) => {
                let mut facts = facts_of(platform, row);
                if facts.os_version.is_none() {
                    let runtimes = self.call("runtimes", &json!({"platform": row["platform"]})).unwrap_or(Value::Null);
                    facts.os_version = release_of(row, &runtimes);
                }
                facts
            }
            None => DeviceFacts { platform, ..DeviceFacts::default() },
        }
    }
}

/// The facts a `devices` row carries: its form factor, device type and OS release, and the Apple
/// family (tvOS, watchOS, visionOS) its sub-platform names.
fn facts_of(platform: Option<PlanPlatform>, row: &Value) -> DeviceFacts {
    let text = |k: &str| row[k].as_str();
    let platform = match text("sub_platform") {
        Some("tvos") => Some(PlanPlatform::Tvos),
        Some("watchos") => Some(PlanPlatform::Watchos),
        Some("visionos") => Some(PlanPlatform::Visionos),
        _ => platform,
    };
    DeviceFacts {
        platform,
        form_factor: text("form_factor").and_then(sim_core::form_factor::FormFactor::parse),
        hardware: text("device_type_id").map(str::to_owned),
        os_version: text("os_version").map(str::to_owned),
        api_level: text("runtime_id").and_then(sim_core::broker::requirement::api_of),
    }
}

/// The OS release of a `devices` row by the runtime it names in `runtimes`, as `session_open`
/// matches an `os` (a row names its runtime, not the release).
fn release_of(row: &Value, runtimes: &Value) -> Option<String> {
    let runtime = runtimes.as_array()?.iter().find(|r| r["identifier"].is_string() && r["identifier"] == row["runtime_id"])?;
    let runtime = serde_json::from_value(runtime.clone()).ok()?;
    sim_core::broker::requirement::release(&runtime).map(|(release, _)| release)
}

struct SystemClock(Instant);

impl Clock for SystemClock {
    fn now_ms(&mut self) -> u64 {
        self.0.elapsed().as_millis() as u64
    }

    fn sleep_ms(&mut self, ms: u64) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

pub(crate) fn wall_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

// ---- The process's runs -----------------------------------------------------------------------

#[derive(Default)]
struct Runs {
    /// Running now: the cancel flag of each.
    live: HashMap<String, Arc<AtomicBool>>,
    /// Finished, oldest first.
    done: VecDeque<(String, Value)>,
}

fn table() -> MutexGuard<'static, Runs> {
    static TABLE: std::sync::OnceLock<Mutex<Runs>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(Runs::default())).lock().unwrap_or_else(|e| e.into_inner())
}

// ---- Names and files --------------------------------------------------------------------------

pub(crate) fn plans_dir(state: &Path) -> PathBuf {
    state.join("broker").join("plans")
}

/// A run id is also a directory name and a metric name: lowercase letters, digits and `_`.
pub(crate) fn valid_run(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_RUN_ID && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn new_run_id() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    format!("plan_{}_{}", wall_ms(), N.fetch_add(1, Ordering::Relaxed))
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or("no parent directory")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

fn record_path(state: &Path, run: &str) -> PathBuf {
    plans_dir(state).join(run).join("record.json")
}

/// The request another process leaves to cancel the run.
fn cancel_path(state: &Path, run: &str) -> PathBuf {
    plans_dir(state).join(run).join("cancel")
}

/// A run's cancel request: the in-process flag, or the file another process left.
struct CancelWatch {
    flag: Arc<AtomicBool>,
    file: PathBuf,
}

impl CancelWatch {
    /// True once a cancel has been asked for (and latches the flag the executor reads).
    fn poll(&self) -> bool {
        if self.flag.load(Ordering::SeqCst) {
            return true;
        }
        if self.file.exists() {
            self.flag.store(true, Ordering::SeqCst);
            return true;
        }
        false
    }
}

/// The run's clock: reading it between steps picks up a cancel file, so the executor's flag check
/// before the next step sees it.
struct WatchedClock<'a> {
    inner: SystemClock,
    watch: &'a CancelWatch,
}

impl Clock for WatchedClock<'_> {
    fn now_ms(&mut self) -> u64 {
        self.watch.poll();
        self.inner.now_ms()
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.inner.sleep_ms(ms);
    }
}

/// The name a status carries: `Outcome`'s, as `sim_plan` has them.
pub(crate) fn outcome_name(o: Outcome) -> &'static str {
    match o {
        Outcome::Passed => "passed",
        Outcome::Failed => "failed",
        Outcome::Canceled => "canceled",
        Outcome::Interrupted => "interrupted",
        Outcome::Skipped => "skipped",
    }
}

fn step_status_name(s: StepStatus) -> &'static str {
    match s {
        StepStatus::Passed => "passed",
        StepStatus::Skipped => "skipped",
        StepStatus::Failed => "failed",
        StepStatus::Interrupted => "interrupted",
    }
}

// ---- The call ---------------------------------------------------------------------------------

/// A call's parameters, checked before anything runs.
pub(crate) struct Request {
    pub(crate) plan: Plan,
    run: String,
    pub(crate) params: std::collections::BTreeMap<String, String>,
    screenshots: bool,
    /// `exact`: every selector is looked up as before AutoMobile's resolver became the default
    /// (#4459): the first node whose own text or id equals the selector's, no ranking, no promotion.
    exact: bool,
    /// The folder of screens the run checks or writes (`plan_screens.rs`).
    screens: Option<screens::Ask>,
    /// What each step that acts is asked to do around its gesture (`act_around.rs`), by
    /// [`around_of`]. Added to a step's call only when the step names none of its own.
    around: Map<String, Value>,
}

/// The parameters `plan_run` hands the steps that act (#4465, #4471), as AutoMobile runs them:
/// - `wait_settled`: after a `tap` only, AutoMobile's embedded gate, 1 s and half a second more on a
///   ticking screen. The call may raise it to 3 s (`{timeout_ms}`, as AutoMobile's per-call
///   `settleTimeoutMs`, whose 0 skips the wait) or turn it off with `false`. The runner itself waits
///   so after a `launch` and a swipe ([`Port::hold_still`]); a node action isn't followed by a wait.
/// - `retry_if_no_change`: a tap's, off unless the call turns it on.
/// - `system_alerts`: around every acting step, the call's mode, else the device's policy.
pub(crate) fn around_of(p: &Value) -> Result<Map<String, Value>, String> {
    let mut around = Map::new();
    if let Some(wait) = sim_core::act_settle::Options::embedded_settings(p.get("wait_settled"))? {
        around.insert("wait_settled".into(), wait);
    }
    match p.get("retry_if_no_change") {
        None | Some(Value::Null) => {}
        Some(v @ Value::Bool(_)) => {
            around.insert("retry_if_no_change".into(), v.clone());
        }
        Some(other) => return Err(format!("`retry_if_no_change` is true or false, not {other}")),
    }
    if let Some(v) = p.get("system_alerts").filter(|v| !v.is_null()) {
        let mode = v.as_str().ok_or_else(|| format!("`system_alerts` is one of {}, not {v}", sim_core::alert_policy::Mode::CHOICES))?;
        sim_core::alert_policy::Mode::parse(mode)?;
        around.insert("system_alerts".into(), v.clone());
    }
    Ok(around)
}

pub(crate) fn parse_request(p: &Value) -> Result<Request, String> {
    let plan = match str_param(p, "plan") {
        None => return Err("give `plan`: a plan file's absolute path, or the plan's YAML".into()),
        Some(t) if t.contains('\n') => {
            let plan = Plan::parse(t).map_err(|e| format!("plan: {e}"))?;
            if let Some(s) = plan.steps.iter().find(|s| s.include.is_some()) {
                return Err(format!(
                    "plan: {}:{}: `include` needs `plan` to be a file path: inline YAML has no directory to resolve it from",
                    s.at.line, s.at.column
                ));
            }
            plan
        }
        // A plan file's includes are read from its directory and below, never outside it.
        Some(path) => {
            let file = Path::new(path);
            if !file.is_absolute() {
                return Err(format!("{path}: give an absolute path"));
            }
            let root = file.parent().ok_or_else(|| format!("{path}: has no directory"))?;
            Plan::load(root, file).map_err(|e| format!("plan: {e}"))?
        }
    };
    let run = match str_param(p, "run") {
        None => new_run_id(),
        Some(r) if valid_run(r) => r.to_owned(),
        Some(r) => return Err(format!("`run` is lowercase letters, digits and `_`, at most {MAX_RUN_ID}: `{r}`")),
    };
    let params = match p.get("params") {
        None | Some(Value::Null) => Default::default(),
        Some(Value::Object(o)) => o
            .iter()
            .map(|(k, v)| match v {
                Value::String(s) => Ok((k.clone(), s.clone())),
                Value::Number(_) | Value::Bool(_) => Ok((k.clone(), v.to_string())),
                _ => Err(format!("`params.{k}` is a string, number or boolean")),
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err("`params` is an object of values for the plan's `${name}` placeholders".into()),
    };
    let screenshots = match str_param(p, "screenshots") {
        None | Some("on_failure") => true,
        Some("never") => false,
        Some(other) => return Err(format!("`screenshots` is on_failure or never, not `{other}`")),
    };
    let exact = match p.get("exact") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("`exact` is true or false".into()),
    };
    Ok(Request { plan, run, params, screenshots, exact, screens: screens::parse(p)?, around: around_of(p)? })
}

pub(crate) fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "plan_run" => {
            let state = crate::state_dir().ok_or("no state directory: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR")?;
            let req = parse_request(p)?;
            let mut device = Map::new();
            for key in ["device", "platform", "set"] {
                if let Some(v) = p.get(key) {
                    device.insert(key.into(), v.clone());
                }
            }
            let owner = str_param(p, "owner").map(str::to_owned);
            // A device that doesn't resolve is refused here, before a run record exists.
            let device_id = crate::methods::resolve(s, p).map(|(_, id)| id)?;
            let mut live = Live { session: s, device: Value::Object(device.clone()) };
            // The perf store is the host's; a host with none records no series.
            let perf = crate::perf::host_store().ok();
            execute(&mut live, &state, perf.as_ref(), &device_id, &Value::Object(device), owner.as_deref(), req)
        }
        "plan_status" => status(&crate::state_dir(), p),
        "plan_cancel" => cancel(&crate::state_dir(), p),
        _ => Err(format!("{method} is not a plan method")),
    }
}

fn run_param(p: &Value) -> Result<&str, String> {
    match str_param(p, "run") {
        Some(r) if valid_run(r) => Ok(r),
        Some(r) => Err(format!("no run `{r}`")),
        None => Err("give `run`, the id `plan_run` answered".into()),
    }
}

/// The run's record: the live process's, else the finished one in memory, else its file (a run
/// the file calls `running` has no live process here: `interrupted`).
pub(crate) fn status(state: &Option<PathBuf>, p: &Value) -> Result<Value, String> {
    let run = run_param(p)?;
    {
        let t = table();
        if let Some((_, rec)) = t.done.iter().rev().find(|(id, _)| id == run) {
            return Ok(rec.clone());
        }
        if t.live.contains_key(run) {
            drop(t);
            return read_file(state, run).map(|r| r.unwrap_or_else(|| json!({"run": run, "status": "running"})));
        }
    }
    match read_file(state, run)? {
        Some(mut rec) => {
            ended_with_its_process(&mut rec);
            Ok(rec)
        }
        None => Err(format!("no run `{run}`")),
    }
}

/// A record read from its file as it now stands: one that says `running` with nothing running it
/// was `interrupted`.
pub(crate) fn ended_with_its_process(rec: &mut Value) {
    let live = |rec: &Value| rec["run"].as_str().is_some_and(|run| table().live.contains_key(run));
    if rec["status"] == "running" && !running_elsewhere(rec, std::process::id()) && !live(rec) {
        rec["status"] = json!(outcome_name(Outcome::Interrupted));
        rec["error"] = json!("the process that ran it is gone; a run is never resumed");
    }
}

/// Whether the record's run belongs to another process (not `me`) that is still alive.
fn running_elsewhere(rec: &Value, me: u32) -> bool {
    rec["pid"].as_u64().and_then(|p| i32::try_from(p).ok()).is_some_and(|p| p > 0 && p as u32 != me && emu_avd::pid_alive(p))
}

fn read_file(state: &Option<PathBuf>, run: &str) -> Result<Option<Value>, String> {
    let Some(state) = state else { return Ok(None) };
    let path = record_path(state, run);
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Asks a running run to stop: the step in progress finishes (a `waitFor` stops polling, and the reads a call makes give way), then the
/// run ends `canceled`. A run of this process gets its flag set; a run of another live process gets
/// a `cancel` file beside its record, which that process's executor checks.
pub(crate) fn cancel(state: &Option<PathBuf>, p: &Value) -> Result<Value, String> {
    cancel_as(state, p, std::process::id())
}

fn cancel_as(state: &Option<PathBuf>, p: &Value, me: u32) -> Result<Value, String> {
    let run = run_param(p)?;
    if let Some(flag) = table().live.get(run) {
        flag.store(true, Ordering::SeqCst);
        return Ok(json!({"run": run, "canceled": true, "status": "running"}));
    }
    let known = status(state, p)?;
    if known["status"] == "running" && running_elsewhere(&known, me) {
        return leave_cancel(state.as_deref().ok_or("no state directory")?, run, &known, || {});
    }
    Err(format!("run `{run}` is not running ({})", known["status"].as_str().unwrap_or("finished")))
}

/// Leaves the cancel file for a run `known` says is running elsewhere. `between` runs after the
/// file is written and before the record is read again (a test's window for the run to end).
fn leave_cancel(state: &Path, run: &str, known: &Value, between: impl FnOnce()) -> Result<Value, String> {
    let file = cancel_path(state, run);
    write_atomic(&file, b"cancel")?;
    between();
    // The run may have ended since the record was read: nothing is left to check the file.
    if let Some(now) = read_file(&Some(state.to_owned()), run)?
        && now["status"] != "running"
    {
        let _ = std::fs::remove_file(&file);
        return Err(format!("run `{run}` already finished ({})", now["status"].as_str().unwrap_or("finished")));
    }
    Ok(json!({"run": run, "canceled": true, "status": "running", "pid": known["pid"]}))
}

// ---- The run ----------------------------------------------------------------------------------

/// Runs `req` through `dispatch`, keeping its record under `state`. `device` is the call's device
/// parameters, added to every step's call; `device_id` keys the perf series.
pub(crate) fn execute(
    dispatch: &mut dyn Dispatch,
    state: &Path,
    perf: Option<&Store>,
    device_id: &str,
    device: &Value,
    owner: Option<&str>,
    req: Request,
) -> Result<Value, String> {
    execute_on(dispatch, state, perf, device_id, device, owner, req, &mut SystemClock(Instant::now()))
}

/// Whether a step, or one in its section, turns the device to an orientation by name.
fn names_orientation(s: &Step) -> bool {
    (s.tool == "rotate" && s.params.contains_key("orientation")) || s.nested.iter().any(names_orientation)
}

/// Whether the main display of an `observe` frame is wider than high before it is turned (#5121): a
/// tablet's or a car's. A frame that can't say, as one read while the display turned, reads as a phone's.
fn built_landscape(frame: &Value) -> bool {
    let Some((_, _, w, h)) = screen_of(frame) else { return false };
    match frame["displays"][0]["rotation"].as_u64() {
        Some(r) if r % 2 == 1 => h > w,
        Some(_) => w > h,
        None => false,
    }
}

/// The plan's steps as calls. Only a plan that names an Android orientation needs to know which way
/// the device is built, and so a read, which gives way to the run's cancel.
fn steps_for(
    dispatch: &mut dyn Dispatch,
    device: &Value,
    req: &Request,
    cancel: &Arc<AtomicBool>,
    file: PathBuf,
) -> Result<Vec<MappedStep>, String> {
    let platform = dispatch.platform();
    let mut plan = req.plan.clone();
    plan.fill_typed(&req.params);
    let turns = platform == Some(PlanPlatform::Android) && plan.steps.iter().any(names_orientation);
    let landscape_natural = turns && {
        let watch = CancelWatch { flag: cancel.clone(), file };
        let bound = sim_android::ui::StartBound {
            deadline: Instant::now() + Duration::from_secs(24 * 3600),
            canceled: Box::new(move || watch.poll()),
        };
        let frame = sim_android::ui::with_start_bound(bound, || dispatch.call("observe", device))
            .map_err(|e| format!("plan: `orientation` needs to know which way the device is built, and it couldn't be read: {e}"))?;
        built_landscape(&frame)
    };
    plan.map_for(Target { platform, landscape_natural }).map_err(|e| format!("plan: {e}"))
}

/// [`execute`] with the clock `waitFor` polls by, so a test needs no real waiting.
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_on(
    dispatch: &mut dyn Dispatch,
    state: &Path,
    perf: Option<&Store>,
    device_id: &str,
    device: &Value,
    owner: Option<&str>,
    req: Request,
    wait_clock: &mut dyn Clock,
) -> Result<Value, String> {
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut t = table();
        if t.live.contains_key(&req.run) || t.done.iter().any(|(id, _)| *id == req.run) || record_path(state, &req.run).exists() {
            return Err(format!("run `{}` exists: give another `run`", req.run));
        }
        t.live.insert(req.run.clone(), cancel.clone());
    }
    let steps = steps_for(dispatch, device, &req, &cancel, cancel_path(state, &req.run)).inspect_err(|_| {
        table().live.remove(&req.run);
    })?;
    let run_dir = plans_dir(state).join(&req.run);
    // A plan with secrets keeps no picture: one can't be redacted.
    let pictures = req.screenshots && req.plan.secret_parameters.is_empty();
    let on = dispatch.platform().map_or("unknown", PlanPlatform::as_str);
    let kept = req.screens.as_ref().map(|ask| screens::Run::open(ask, on, &steps, run_dir, pictures)).transpose().inspect_err(|_| {
        table().live.remove(&req.run);
    })?;
    let started = wall_ms();
    let head = json!({"run": req.run, "device": device_id, "plan": req.plan.name, "status": "running", "started_ms": started, "pid": std::process::id()});
    // A failed first write is no reason to refuse the run: the record is written again at its end.
    let _ = write_atomic(&record_path(state, &req.run), head.to_string().as_bytes());

    let opts = RunOptions {
        params: req.params.clone(),
        secret_parameters: req.plan.secret_parameters.clone(),
        screenshots_on_failure: req.screenshots,
        capture: Capture::Observe,
        retry_delay_ms: 500,
        facts: dispatch.facts(device_id),
        requires: req.plan.requires.clone(),
    };
    let watch = CancelWatch { flag: cancel.clone(), file: cancel_path(state, &req.run) };
    let mut port = Port {
        dispatch,
        device: device.clone(),
        owner: owner.map(str::to_owned),
        clock: wait_clock,
        watch: &watch,
        stopped_wait: false,
        exact: req.exact,
        around: req.around.clone(),
        neighbors: (None, None),
        sent: Sent::default(),
        pair: None,
        first_tap_end: None,
        target: None,
        aim: None,
        screen: None,
        screens: kept,
    };
    let mut ports = Ports { default: &mut port, devices: Default::default() };
    let mut clock = WatchedClock { inner: SystemClock(Instant::now()), watch: &watch };
    let mut record = run(&steps, &opts, &mut ports, &mut clock, &cancel);
    // A cancel that stopped a `waitFor` ends the run `canceled`, not failed.
    if port.stopped_wait {
        record.outcome = Outcome::Canceled;
        record.error = None;
    }

    let mut kept = port.screens.take();
    if let Some(kept) = &mut kept
        && let Err(e) = kept.finish(record.outcome == Outcome::Passed)
    {
        record.outcome = Outcome::Failed;
        record.error = Some(e);
    }
    let (mut doc, captures) = render(&req, device_id, started, &record);
    if let Some(kept) = kept {
        kept.describe(&mut doc);
    }
    let dir = plans_dir(state).join(&req.run);
    for (name, v) in &captures {
        let _ = write_atomic(&dir.join(name), v.to_string().as_bytes());
    }
    if let Err(e) = write_atomic(&record_path(state, &req.run), doc.to_string().as_bytes()) {
        sim_core::serve_log::warn("sim_api", &format!("simee: plan_run: {e}"));
    }
    // Nothing reads the request after the final record.
    let _ = std::fs::remove_file(cancel_path(state, &req.run));
    if let Some(store) = perf {
        push_series(store, device_id, &req.run, started, &record);
    }
    let mut t = table();
    t.live.remove(&req.run);
    t.done.push_back((req.run.clone(), doc.clone()));
    while t.done.len() > KEEP {
        t.done.pop_front();
    }
    Ok(doc)
}

/// The record as the API answers it, and the captures to write beside it (their file names).
fn render(req: &Request, device: &str, started: u64, rec: &RunRecord) -> (Value, Vec<(String, Value)>) {
    let mut captures = Vec::new();
    let steps: Vec<Value> = rec
        .steps
        .iter()
        .map(|s| {
            let mut v = json!({
                "index": s.index, "tool": s.tool, "status": step_status_name(s.status), "attempts": s.attempts,
                "start_ms": s.start_ms, "end_ms": s.end_ms, "duration_ms": s.end_ms.saturating_sub(s.start_ms),
                "calls": s.calls.iter().map(|c| json!({"method": c.method, "args": c.args})).collect::<Vec<_>>(),
            });
            let o = v.as_object_mut().expect("an object");
            if let Some(d) = &s.device {
                o.insert("device".into(), json!(d));
            }
            if let Some(l) = &s.label {
                o.insert("label".into(), json!(l));
            }
            if let Some(e) = &s.error {
                o.insert("error".into(), json!(e));
            }
            if s.expected_failure {
                o.insert("expected_failure".into(), json!(true));
            }
            if let Some(r) = &s.skip_reason {
                o.insert("skip_reason".into(), json!(r));
            }
            if let Some(f) = &s.source {
                o.insert("source".into(), json!(f));
            }
            if !s.ignored.is_empty() {
                o.insert("ignored".into(), json!(s.ignored));
            }
            if !s.expectations.is_empty() {
                let list: Vec<Value> = s
                    .expectations
                    .iter()
                    .map(|e| match &e.error {
                        Some(err) => json!({"label": e.label, "passed": e.passed, "error": err}),
                        None => json!({"label": e.label, "passed": e.passed}),
                    })
                    .collect();
                o.insert("expectations".into(), json!(list));
            }
            if let Some(c) = &s.capture {
                let name = format!("step-{}.capture.json", s.index);
                o.insert("capture_file".into(), json!(name));
                captures.push((name, c.clone()));
            }
            if let Some(e) = &s.capture_error {
                o.insert("capture_error".into(), json!(e));
            }
            if let Some(sec) = &s.section {
                let nested: Vec<Value> = sec
                    .steps
                    .iter()
                    .map(|n| {
                        let mut v = json!({"index": n.index, "tool": n.tool, "status": step_status_name(n.status), "attempts": n.attempts});
                        if let Some(e) = &n.error {
                            v["error"] = json!(e);
                        }
                        if let Some(r) = &n.skip_reason {
                            v["skip_reason"] = json!(r);
                        }
                        if !n.ignored.is_empty() {
                            v["ignored"] = json!(n.ignored);
                        }
                        v
                    })
                    .collect();
                o.insert(
                    "section".into(),
                    json!({"lock": sec.lock, "device_count": sec.device_count, "wait_ms": sec.wait_ms, "hold_ms": sec.hold_ms, "steps": nested}),
                );
            }
            v
        })
        .collect();
    let mut doc = json!({
        "run": req.run, "device": device, "plan": req.plan.name, "status": outcome_name(rec.outcome),
        "started_ms": started, "ended_ms": started + rec.end_ms.saturating_sub(rec.start_ms),
        "duration_ms": rec.end_ms.saturating_sub(rec.start_ms), "pid": std::process::id(), "steps": steps,
    });
    if let Some(e) = &rec.error {
        doc["error"] = json!(e);
    }
    (doc, captures)
}

/// One series per run: each step's duration, at the Unix ms the step ended.
fn push_series(store: &Store, device: &str, run: &str, started: u64, rec: &RunRecord) {
    let Ok(mut w) = store.writer(device) else { return };
    let metric = format!("plan.{run}.step_ms");
    let mut last = 0i64;
    for s in &rec.steps {
        let t = ((started + s.end_ms.saturating_sub(rec.start_ms)) as i64).max(last + 1);
        if w.push(&metric, t, s.end_ms.saturating_sub(s.start_ms) as f64).is_ok() {
            last = t;
        }
    }
    let _ = w.flush();
}

// ---- The step port ----------------------------------------------------------------------------

struct Port<'a> {
    dispatch: &'a mut dyn Dispatch,
    device: Value,
    owner: Option<String>,
    clock: &'a mut dyn Clock,
    watch: &'a CancelWatch,
    /// A cancel ended a `waitFor` early.
    stopped_wait: bool,
    /// Set by `exact`: every selector is looked up the old way (`Matching::legacy`).
    exact: bool,
    /// What an acting step on Android is asked around its gesture ([`Request::around`]).
    around: Map<String, Value>,
    /// The methods just before and after the call being sent, in its step (`StepPort::surrounded_by`).
    neighbors: (Option<String>, Option<String>),
    /// What this step has sent so far, retries and earlier taps of a double tap included.
    sent: Sent,
    /// A double tap whose first tap asked for the retry, until its second tap is answered (#4639).
    pair: Option<pair::Pair>,
    /// When the first tap of a double tap ended, until its second is sent (#4655).
    first_tap_end: Option<u64>,
    /// The screen the element about to be tapped was found in (#4649), until the tap takes it: the one
    /// `retry_if_no_change` judges against, as AutoMobile does, instead of a read just before the tap.
    target: Option<Found>,
    /// The element of the next tap, when a screen reader takes the touches (`reader_press`).
    aim: Option<Aim>,
    /// The recording's screens, when the run checks or writes them (#5476).
    screens: Option<screens::Run>,
    /// The screen's width, height and pixels per point, once this step read them for a `tapAt` or
    /// `swipeAt` (#4783).
    screen: Option<(i64, i64, f64)>,
}

/// The calls of one step that went out: sure (answered) and unsure (failed in a way that leaves it
/// open that the gesture landed).
#[derive(Default, Clone, Copy)]
struct Sent {
    sure: u32,
    unsure: u32,
}

impl Sent {
    /// What a cancel's message adds about the calls before the one it cut.
    fn earlier(self) -> String {
        match (self.sure, self.unsure) {
            (0, 0) => String::new(),
            (sure, 0) => format!("; {sure} earlier call(s) of this step were sent"),
            (0, unsure) => format!("; {unsure} earlier call(s) of this step may have been sent"),
            (sure, unsure) => format!("; {sure} earlier call(s) of this step were sent and {unsure} may have been"),
        }
    }
}

/// Methods that read the device and change nothing: a cancel or an error in one sends no gesture.
fn is_read(method: &str) -> bool {
    matches!(method, "observe" | "screenshot")
}

impl Port<'_> {
    fn send(&mut self, method: &str, args: Value) -> Result<Value, String> {
        let mut args = match args {
            Value::Object(o) => o,
            _ => Map::new(),
        };
        gesture_args(method, &mut args);
        // Taken by any call that sends, so a screen found for one call is never another's.
        let found = if is_read(method) { None } else { self.target.take() };
        // A double tap's two taps stay taps, as in AutoMobile: pressed one by one they would press twice.
        let in_pair = self.neighbors.0.as_deref() == Some("tap") || self.neighbors.1.as_deref() == Some("tap");
        let aim = if is_read(method) { None } else { self.aim.take().filter(|_| !in_pair) };
        let mut judged_against = None;
        let gated = matches!(self.dispatch.platform(), Some(PlanPlatform::Android | PlanPlatform::Ios));
        if crate::act_around::METHODS.contains(&method) && gated {
            // A double tap is two calls that must land inside Android's 300 ms double-tap window and,
            // for the detector, more than 40 ms apart (`pair_gap` paces them): no wait, retry or alert
            // read goes between them. The wait comes once, after the second (or after the pair's retry,
            // `plan_run_pair.rs`); the alert policy (which reads before and after) is left out of a tap sequence.
            let (before, after) = (self.neighbors.0.as_deref() == Some("tap"), self.neighbors.1.as_deref() == Some("tap"));
            let in_sequence = method == "tap" && (before || after);
            for (k, v) in &self.around {
                let wanted = match k.as_str() {
                    "system_alerts" => !in_sequence,
                    // The wait and the retry are a tap's (AutoMobile settles after taps only, and a swipe
                    // or a node action is never sent twice).
                    // The wait after a pair that is retried comes after the last pair sent (`plan_run_pair.rs`).
                    "wait_settled" => method == "tap" && !after && self.pair.is_none(),
                    // `ensure_checked` reads the toggle after its tap; a second tap would flip it back,
                    // and `tap` refuses the two together (#5109).
                    "retry_if_no_change" if args.contains_key("ensure_checked") => false,
                    _ => method == "tap" && !in_sequence,
                };
                if wanted {
                    args.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
            if method == "tap" && !in_sequence && args.get("retry_if_no_change") == Some(&Value::Bool(true)) {
                judged_against = found;
            }
        }
        if let Value::Object(d) = &self.device {
            for (k, v) in d {
                args.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        if let Some(o) = &self.owner {
            args.entry("owner").or_insert_with(|| json!(o));
        }
        crate::act_around::with_found(judged_against, || with_aim(aim, || self.dispatch.call(method, &Value::Object(args))))
    }

    /// [`Port::send`] for a gesture or node action. Its own reads (the alert check before and the
    /// wait after, `act_around`) can start the UI server too, so they run under this run's cancel,
    /// as a `waitFor`'s observe does, and under `within_ms` when given. What goes out is counted
    /// for the step.
    fn send_bounded(&mut self, method: &str, args: Value, within_ms: Option<u64>) -> Result<Value, String> {
        let bound = self.start_bound(within_ms);
        let answer = sim_android::ui::with_start_bound(bound, || self.send(method, args));
        if !is_read(method) {
            match &answer {
                Ok(_) => self.sent.sure += 1,
                Err(e) if !e.starts_with(sim_android::ui::NOT_SENT) => self.sent.unsure += 1,
                Err(_) => {}
            }
        }
        answer
    }

    /// The bound a read under this run gets: its cancel, and `within_ms` of time when given.
    fn start_bound(&self, within_ms: Option<u64>) -> sim_android::ui::StartBound {
        // With no time given, the start keeps its own budget and only the cancel is added.
        let limit = within_ms.map_or(Duration::from_secs(24 * 3600), |ms| Duration::from_millis(ms.max(1)));
        let watch = CancelWatch { flag: self.watch.flag.clone(), file: self.watch.file.clone() };
        sim_android::ui::StartBound { deadline: Instant::now() + limit, canceled: Box::new(move || watch.poll()) }
    }

    fn observe(&mut self) -> Result<Value, PortError> {
        self.send("observe", json!({})).map_err(PortError::Failed)
    }

    /// An observe that gives way to this run's cancel while it starts the UI server (minutes in
    /// software mode, #4389), and, with `within_ms`, to that much time (a `waitFor`'s timeout, a
    /// search's `maxTime`). A cancel ends the run `canceled`: `doing` says what it interrupted.
    fn observe_within(&mut self, within_ms: Option<u64>, doing: &str) -> Result<Value, PortError> {
        let bound = self.start_bound(within_ms);
        match sim_android::ui::with_start_bound(bound, || self.observe()) {
            Err(_) if self.watch.poll() => {
                self.stopped_wait = true;
                Err(PortError::Interrupted(format!("canceled while {doing}{}", self.sent.earlier())))
            }
            frame => frame,
        }
    }

    /// Reads the screen until `query` has a point to press, for `search_ms` (0: one look), and answers
    /// the last read with what it gave. A selector that can't be used, or that names several where it
    /// asked for one, won't change by waiting.
    fn look(&mut self, query: &Query, goal: Goal, search_ms: u64) -> Result<(Value, PressPoint), PortError> {
        let start = self.clock.now_ms();
        loop {
            reader_press::note(Takes::No);
            let frame = self.observe_within(None, "looking for the element")?;
            let typed = frame_of(&frame)?;
            let settled = match pick(&typed, query, goal) {
                Ok(found) => found.tap_point(&typed).is_ok(),
                Err(e) => matches!(e, lookup::Error::Invalid(_) | lookup::Error::Ambiguous { .. }),
            };
            let spent = self.clock.now_ms().saturating_sub(start);
            if settled || spent >= search_ms {
                let point = tap_point(&frame, query, goal);
                return Ok((frame, point));
            }
            if self.watch.poll() {
                self.stopped_wait = true;
                return Err(PortError::Interrupted(format!("canceled while looking for the element{}", self.sent.earlier())));
            }
            self.clock.sleep_ms(by_selector::POLL_MS.min(search_ms - spent));
        }
    }

    /// The step's selector as a query, `exact` applied; a key it doesn't know, or one `exact` has no
    /// answer to, fails the step.
    fn query(&self, selector: &Map<String, Value>) -> Result<Query, PortError> {
        let named = |e: String| PortError::Failed(format!("selector {}: {e}", Value::Object(selector.clone())));
        let q = Query::from_json_for(selector, self.exact).map_err(named)?;
        if self.exact { q.legacy().map_err(named) } else { Ok(q) }
    }
}

/// How long a `launch` gets to put the app's window on screen, before the wait for it to hold still.
const APP_SHOWN_MS: u64 = 5000;

/// How long a read of [`Port::hold_still`] may take to answer.
const STILL_READ_MS: u64 = 1500;

impl Port<'_> {
    /// The wait after a `launch` or a swipe (#4982): until `app`'s window is on screen, then until two
    /// reads agree, so the next step doesn't act on the screen before it. That is 2.5 s at most, or what
    /// the run's `wait_settled` names, and `false` turns both waits off. The step has done its work: a wait that runs out, or a
    /// screen that can't be read, doesn't fail it. A cancel ends the wait; the caller sees it.
    fn hold_still(&mut self, app: Option<&str>) {
        if !matches!(self.dispatch.platform(), Some(PlanPlatform::Android | PlanPlatform::Ios)) {
            return;
        }
        let asked = self.around.get("wait_settled").map(|w| sim_core::act_settle::Options::parse(Some(w), false));
        let Some(Ok(Some(mut options))) = asked else { return };
        if options == sim_core::act_settle::Options::embedded() {
            // The default is a tap's. A fling or a cold start takes longer to come to rest.
            options.timeout_ms = sim_core::act_settle::DEFAULT_TIMEOUT_MS;
        }
        let read = |port: &mut Self| {
            let bound = Duration::from_millis(STILL_READ_MS);
            sim_android::ui::with_answer_limit(bound, || port.observe_within(None, "waiting for the screen to hold still"))
        };
        if let Some(app) = app {
            let started = self.clock.now_ms();
            loop {
                let Ok(frame) = read(self) else { return };
                let shown = |f: ObserveFrame| f.windows.iter().any(|w| w.app.as_deref() == Some(app) && w.root.is_some());
                if frame_of(&frame).is_ok_and(shown) || self.clock.now_ms().saturating_sub(started) >= APP_SHOWN_MS {
                    break;
                }
                self.clock.sleep_ms(options.poll_ms);
            }
        }
        let port = std::cell::RefCell::new(self);
        sim_core::act_settle::wait(
            options,
            || {
                read(&mut port.borrow_mut()).map_err(|e| match e {
                    PortError::Failed(m) | PortError::Interrupted(m) => m,
                })
            },
            || port.borrow_mut().clock.now_ms(),
            |ms| port.borrow_mut().clock.sleep_ms(ms),
        );
    }
}

/// An `observe` answer as the typed frame the resolver reads.
fn frame_of(frame: &Value) -> Result<ObserveFrame, PortError> {
    ObserveFrame::from_value(frame).map_err(PortError::Failed)
}

fn way_of(direction: &str) -> Result<Direction, PortError> {
    Direction::parse(direction).ok_or_else(|| PortError::Failed(format!("`direction` is up, down, left or right, not `{direction}`")))
}

/// Why a lookup failed: nothing matched (the step names its selector), or the selector or its
/// matches were not usable.
fn lookup_error(selector: &Map<String, Value>, e: &lookup::Error) -> PortError {
    match e {
        lookup::Error::NotFound => not_found(selector),
        other => PortError::Failed(format!("selector {}: {other}", Value::Object(selector.clone()))),
    }
}

impl StepPort for Port<'_> {
    fn surrounded_by(&mut self, previous: Option<&str>, next: Option<&str>) {
        self.neighbors = (previous.map(str::to_owned), next.map(str::to_owned));
    }

    fn call(&mut self, method: &str, args: Value) -> Result<Value, PortError> {
        if is_read(method) {
            // A read sends nothing, but a cancel that cuts it ends the step `interrupted` and the run
            // `canceled` (once: no retry), with what the step's earlier calls sent. The failure
            // capture isn't this: it goes through `capture` and never ends the run.
            let earlier = self.sent.earlier();
            return match self.send_bounded(method, args, None) {
                Err(_) if self.watch.poll() => {
                    self.stopped_wait = true;
                    Err(PortError::Interrupted(format!("canceled during {method}{earlier}")))
                }
                answer => answer.map_err(PortError::Failed),
            };
        }
        // A cancel anywhere in the call ends the step `canceled`, never passed, and says whether the
        // gesture went out. Only what is certain is "not sent": a cancel checked before the call, or
        // an error that says it (`NOT_SENT`). Any other error may follow a gesture that landed.
        let earlier = self.sent.earlier();
        if self.watch.poll() {
            self.stopped_wait = true;
            return Err(PortError::Interrupted(format!("canceled before {method}: it was not sent{earlier}")));
        }
        self.pair_gap(method)?;
        let mut args = args;
        self.pair_start(method, &mut args)?;
        let app = args.get("bundle_id").and_then(Value::as_str).filter(|_| method == "launch").map(str::to_owned);
        let answer = if self.is_pair_second(method) { self.pair_second(args) } else { self.send_bounded(method, args, None) };
        self.pair_first_sent(method, answer.is_ok());
        if answer.is_ok() && matches!(method, "launch" | "swipe" | "scroll") {
            self.hold_still(app.as_deref());
        }
        if !self.watch.poll() {
            return answer.map_err(PortError::Failed);
        }
        self.stopped_wait = true;
        Err(PortError::Interrupted(match answer {
            Ok(_) => format!("canceled during {method}: it was already sent, observe before retrying{earlier}"),
            Err(e) if e.starts_with(sim_android::ui::NOT_SENT) => format!("canceled during {method}: it was not sent ({e}){earlier}"),
            Err(e) => format!("canceled during {method}: it may or may not have been sent ({e}); observe before retrying{earlier}"),
        }))
    }

    fn capture(&mut self, method: &str) -> Result<Value, PortError> {
        // A cancel here ends the capture, never the failure it follows.
        self.send_bounded(method, json!({}), None).map_err(PortError::Failed)
    }

    fn step_passed(&mut self, step: &MappedStep, redact: &dyn Fn(&str) -> String) -> Result<(), PortError> {
        self.screen_after(step, redact)
    }

    fn step_started(&mut self) {
        self.pair = None;
        self.first_tap_end = None;
        self.target = None;
        self.aim = None;
        self.screen = None;
        self.sent = Sent::default();
    }

    fn resolve(&mut self, resolve: &Resolve, args: &mut Map<String, Value>) -> Result<(), PortError> {
        match resolve {
            Resolve::Element { selector, checked: Some(on), search_ms, .. } => {
                // `tap` reads the toggle, taps it only when it is in the other state and checks that it flipped.
                self.query(selector)?;
                if self.exact {
                    return Err(PortError::Failed(
                        "`ensureChecked` finds its element as `tap` does: run the plan without `exact: true`".into(),
                    ));
                }
                args.insert("selector".into(), Value::Object(selector.clone()));
                args.insert("ensure_checked".into(), json!(on));
                args.insert("search_ms".into(), json!(search_ms));
                self.target = None;
                Ok(())
            }
            Resolve::Element { selector, stable, retry, checked: None, field, search_ms } => {
                let query = self.query(selector)?;
                // AutoMobile runs `preTapStability` and `retryIfNoChange` (together, as `ensureTap`) on Android
                // only: elsewhere the tap goes as it would without them.
                let android = self.dispatch.platform() == Some(PlanPlatform::Android);
                let stable = *stable && android;
                if *retry && android {
                    // `tap` judges the screen 300 ms after the tap against the one the element was found in:
                    // only an unchanged screen (nodes and bounds as they were) is tapped again, at the same point.
                    args.insert("retry_if_no_change".into(), json!(true));
                }
                (self.target, self.aim) = (None, None);
                let goal = if *field { Goal::Field } else { Goal::Tap };
                let (frame, point) = self.look(&query, goal, *search_ms)?;
                if stable {
                    return self.stable_point(selector, &query, &frame_of(&frame)?, args);
                }
                let (x, y) = point
                    .map_err(|e| PortError::Failed(format!("selector {}: {e}", Value::Object(selector.clone()))))?
                    .ok_or_else(|| not_found(selector))?;
                args.insert("x".into(), json!(x));
                args.insert("y".into(), json!(y));
                self.aim = aim_at(&frame, &query, goal);
                // The tap is aimed at this frame's hierarchy.
                if android {
                    self.target = Found::of(&frame);
                }
                Ok(())
            }
            Resolve::Wait { selector, timeout_ms, gone, shown } => {
                let query = if shown.is_some() && selector.is_empty() { None } else { Some(self.query(selector)?) };
                let start = self.clock.now_ms();
                loop {
                    if self.watch.poll() {
                        self.stopped_wait = true;
                        return Err(PortError::Interrupted(format!("canceled while waiting{}", self.sent.earlier())));
                    }
                    // The observe may start the UI server, which can take minutes in software mode:
                    // it gets only what's left of the step's timeout, and gives way to a cancel.
                    let left = timeout_ms.saturating_sub(self.clock.now_ms().saturating_sub(start));
                    let frame = self.observe_within(Some(left), "waiting")?;
                    let frame = frame_of(&frame)?;
                    // A read without the app's elements doesn't show that this one is gone (#5111).
                    let unread = frame.unread().filter(|_| *gone);
                    let there = match (shown, &query) {
                        (Some(s), q) => lookup::shows(&frame, q.as_ref(), &s.text, s.exact)
                            .and_then(|yes| if yes { Ok(()) } else { Err(lookup::Error::NotFound) }),
                        (None, Some(q)) => lookup::resolve(&frame, q, Intent::Inspect).map(drop),
                        (None, None) => Err(lookup::Error::NotFound),
                    };
                    match there {
                        Ok(_) if !gone => return Ok(()),
                        Err(lookup::Error::NotFound) if *gone && unread.is_none() => return Ok(()),
                        // Several matches are still there, whichever is meant.
                        Err(lookup::Error::Ambiguous { .. }) if *gone => {}
                        // A selector that can't be used, or one that names several nodes, won't
                        // change by waiting: say so now rather than at the timeout.
                        Err(e @ (lookup::Error::Invalid(_) | lookup::Error::Ambiguous { .. })) => return Err(lookup_error(selector, &e)),
                        Ok(_) | Err(_) => {}
                    }
                    if self.clock.now_ms().saturating_sub(start) >= *timeout_ms {
                        if let Some(why) = unread {
                            return Err(PortError::Failed(format!(
                                "selector {}: not shown to be gone after {timeout_ms} ms: {why}",
                                Value::Object(selector.clone())
                            )));
                        }
                        if *gone {
                            return Err(PortError::Failed(format!(
                                "selector {}: still on screen after {timeout_ms} ms",
                                Value::Object(selector.clone())
                            )));
                        }
                        let missing = match shown {
                            None => no_match(selector),
                            Some(s) => {
                                let of = if selector.is_empty() {
                                    "nothing on screen".to_owned()
                                } else {
                                    format!("no element of {}", Value::Object(selector.clone()))
                                };
                                format!("{of} shows {}{:?}", if s.exact { "exactly " } else { "" }, s.text)
                            }
                        };
                        return Err(PortError::Failed(format!("{missing} within {timeout_ms} ms")));
                    }
                    self.clock.sleep_ms(POLL_MS);
                }
            }
            Resolve::ShapeBounds { selector } => {
                let query = self.query(selector)?;
                let frame = frame_of(&self.observe_within(None, "looking for the element")?)?;
                let b = lookup::resolve(&frame, &query, Intent::Inspect).map_err(|e| lookup_error(selector, &e))?.bounds;
                let shape = args.get_mut("shapes").and_then(|s| s.get_mut(0)).and_then(Value::as_object_mut);
                shape
                    .ok_or_else(|| PortError::Failed("the call has no shape to fill".into()))?
                    .insert("bounds".into(), json!({"x": b.x, "y": b.y, "width": b.width, "height": b.height}));
                Ok(())
            }
            Resolve::Points { space } => {
                // A double tap's second point is the first's: another read would miss the pair's window.
                let (w, h, scale) = match self.screen {
                    Some(size) => size,
                    None => {
                        let frame = self.observe_within(None, "reading the screen's size")?;
                        let (_, _, w, h) =
                            screen_of(&frame).ok_or_else(|| PortError::Failed("the observe frame has no display size".into()))?;
                        // AutoMobile's native unit is the pixel on Android and the point on iOS.
                        let points = self.dispatch.platform() != Some(PlanPlatform::Android);
                        let scale = frame["displays"][0]["scale"].as_f64().filter(|s| points && *s > 0.0).unwrap_or(1.0);
                        *self.screen.insert((w, h, scale))
                    }
                };
                for (key, side) in [("x", w), ("y", h), ("x1", w), ("y1", h), ("x2", w), ("y2", h)] {
                    let Some(v) = args.get_mut(key) else { continue };
                    // A placeholder's value is text.
                    let n = v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()).filter(|n: &f64| n.is_finite());
                    let n = n.ok_or_else(|| PortError::Failed(format!("`{key}` is a number, not {v}")))?;
                    *v = json!(space.pixel(n, side, scale));
                }
                Ok(())
            }
            // AutoMobile's `getSwipeWithinBounds` across the container, or its auto target (#5123).
            Resolve::Gesture { direction, container, screen, .. } => {
                let way = way_of(direction)?;
                let query = container.as_ref().map(|sel| self.query(sel)).transpose()?;
                let frame = frame_of(&self.observe_within(None, "looking for the container")?)?;
                let area = if *screen && query.is_none() {
                    scroll_search::screen_area(&frame)
                } else {
                    scroll_search::pick_container(&frame, way, query.as_ref(), None)
                };
                let area = area.map_err(|e| match container {
                    Some(sel) => lookup_error(sel, &e),
                    None => PortError::Failed(e.to_string()),
                })?;
                let m = scroll_search::plan_move(area, way, SWIPE_TRAVEL);
                // The method's own parameters are written once it is known ([`gesture_args`]).
                args.insert("gesture".into(), json!({"x": m.x, "y": m.y, "dx": m.dx, "dy": m.dy}));
                Ok(())
            }
        }
    }

    /// A swipe or scroll with `lookFor` (#4461): swipes through `sim_core`'s scroll search until
    /// the element shows, on either platform, with this run's clock and cancel.
    fn search(&mut self, method: &str, resolve: &Resolve) -> Searched {
        let mut swipes = 0;
        let outcome = self.searching(method, resolve, &mut swipes);
        Searched { outcome, swipes }
    }
}

impl Port<'_> {
    /// A tap's `preTapStability` (#4561): reads the element again until two reads agree on its
    /// bounds (`sim_core::selector::stable_tap`), then fills `x` and `y` from the last frame. Each
    /// read is under this run's cancel; a cancel sends nothing, and says so.
    fn stable_point(
        &mut self,
        selector: &Map<String, Value>,
        query: &Query,
        first: &ObserveFrame,
        args: &mut Map<String, Value>,
    ) -> Result<(), PortError> {
        let mut reader = Holding { port: self, last: None };
        let done = stable_tap::wait_stable(&mut reader, query, first);
        let last = reader.last.take();
        let name = Value::Object(selector.clone());
        match done {
            Ok(stable) => {
                args.insert("x".into(), json!(stable.point.0));
                args.insert("y".into(), json!(stable.point.1));
                // The loop ends on the read its point came from: the hierarchy the tap is aimed at.
                self.target = last.as_ref().and_then(Found::of);
                self.aim = last.as_ref().and_then(|frame| aim_at(frame, query, Goal::Tap));
                Ok(())
            }
            Err(stable_tap::Failure::Canceled) => {
                self.stopped_wait = true;
                // What was sent before this wait (a retried double tap's first tap) is said, not "nothing".
                let sent = match self.sent.earlier() {
                    e if e.is_empty() => ": nothing was sent".to_owned(),
                    e => format!(": no tap was sent for this element, but{}", &e[1..]),
                };
                Err(PortError::Interrupted(format!("canceled while waiting for the element to hold still{sent}")))
            }
            Err(stable_tap::Failure::Selector(e)) => Err(lookup_error(selector, &e)),
            Err(stable_tap::Failure::Stale { was, now }) => Err(PortError::Failed(format!(
                "selector {name}: stale tap target: the element read again has id {} where it had `{was}`; observe again before acting",
                now.map_or_else(|| "none".to_owned(), |n| format!("`{n}`"))
            ))),
            Err(stable_tap::Failure::NoFrames { count, last }) => Err(PortError::Failed(format!(
                "selector {name}: tap aborted: the screen could not be read {count} times in a row ({last}); the UI server may need a restart"
            ))),
            Err(stable_tap::Failure::Unstable { polls, last }) => {
                let why = last.map_or_else(String::new, |l| format!(" Last read: {l}"));
                Err(PortError::Failed(format!(
                    "selector {name}: tap aborted: could not re-find the element with stable bounds after {polls} reads (refusing to tap where it was first seen). \
                     The UI may still be updating (a list, the keyboard, a loading overlay or an animation).{why}"
                )))
            }
        }
    }

    /// [`StepPort::search`]'s work: the step's answer, and `swipes` set to what was sent even when
    /// the search fails, so the record shows what was tried.
    fn searching(&mut self, method: &str, resolve: &Resolve, swipes: &mut u32) -> Result<Value, PortError> {
        let Resolve::Gesture { direction, container, look_for: Some(look_for), max_swipes, max_time_ms, max_unchanged, .. } = resolve
        else {
            return Err(PortError::Failed("a search needs a gesture with `lookFor`".into()));
        };
        let way = way_of(direction)?;
        let target = self.query(look_for)?;
        let container = container.as_ref().map(|sel| self.query(sel)).transpose()?;
        let default = Limits::default();
        let limits = Limits {
            max_swipes: *max_swipes,
            max_time_ms: max_time_ms.unwrap_or(default.max_time_ms),
            max_unchanged: max_unchanged.unwrap_or(default.max_unchanged),
        };
        let req = scroll_search::Request { target, direction: way, container, limits };
        let before_search = self.sent;
        let mut probe =
            Probe { port: self, method, canceled: false, cut: None, ends_at: Instant::now() + Duration::from_millis(limits.max_time_ms) };
        let done = scroll_search::search(&mut probe, &req);
        let canceled = probe.canceled;
        let cut = probe.cut.take();
        // Swipes that failed in a way that leaves it open that they landed, since the search began.
        let unsure = self.sent.unsure - before_search.unsure;
        let what = format!("element {}", Value::Object(look_for.clone()));
        // Says what the search really did: "has scrolled" only for a swipe that was answered, "may
        // have landed" for one that failed unsure, and "nothing was sent" only when every call
        // counted is sure not to have gone out. The cut swipe's own error stays in.
        let interrupted = |sent: u32| {
            let moved = match (sent, unsure) {
                (0, 0) => ": nothing was sent".to_owned(),
                (_, 0) => ": the screen has scrolled, observe before retrying".to_owned(),
                (0, u) => format!("; {u} may have landed: the screen may have scrolled, observe before retrying"),
                (_, u) => format!("; {u} more may have landed: the screen has scrolled, observe before retrying"),
            };
            let cut = cut.as_ref().map_or_else(String::new, |e| format!(" (the swipe that was cut: {e})"));
            PortError::Interrupted(format!("canceled while looking for {what} after {sent} swipes{moved}{cut}{}", before_search.earlier()))
        };
        match done {
            // A swipe or an observe a cancel cut short fails the search; the cancel is the reason,
            // and the run ends `canceled`, not `interrupted`.
            Err(f) if canceled => {
                *swipes = f.swipes;
                self.stopped_wait = true;
                Err(interrupted(f.swipes))
            }
            Err(f) => {
                *swipes = f.swipes;
                let moved = if f.swipes > 0 { format!(" ({} swipes were sent: the screen has scrolled)", f.swipes) } else { String::new() };
                Err(PortError::Failed(format!("lookFor {}: {}{moved}", Value::Object(look_for.clone()), f.message)))
            }
            Ok(report) => {
                *swipes = report.swipes;
                match &report.ended {
                    Ended::Found(_) => Ok(report.to_json()),
                    Ended::Canceled => {
                        self.stopped_wait = true;
                        Err(interrupted(report.swipes))
                    }
                    Ended::Missed(_) => Err(PortError::Failed(report.miss_message(&req, &what).unwrap_or_else(|| no_match(look_for)))),
                }
            }
        }
    }
}

/// The stability loop's view of the device: this run's observe, clock and cancel.
struct Holding<'a, 'p> {
    port: &'a mut Port<'p>,
    /// The last read that was a frame, as the `observe` method answered it.
    last: Option<Value>,
}

impl stable_tap::Reader for Holding<'_, '_> {
    fn observe(&mut self) -> Result<ObserveFrame, String> {
        let message = |e: PortError| match e {
            PortError::Failed(m) | PortError::Interrupted(m) => m,
        };
        // The server is up (the step's own look read it): a read gets AutoMobile's 800 ms, and one that
        // runs out is a failed read. Its connection is dropped, so a late answer can't pass for the next.
        let bound = Duration::from_millis(stable_tap::READ_LIMIT_MS);
        let frame = sim_android::ui::with_answer_limit(bound, || self.port.observe_within(None, "waiting for the element to hold still"))
            .map_err(message)?;
        let typed = frame_of(&frame).map_err(message)?;
        self.last = Some(frame);
        Ok(typed)
    }

    fn now_ms(&mut self) -> u64 {
        self.port.clock.now_ms()
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.port.clock.sleep_ms(ms);
    }

    fn canceled(&mut self) -> bool {
        self.port.watch.poll()
    }
}

/// How long a search swipe's stroke takes: slow, so the list doesn't fling past the element
/// (AutoMobile's `lookFor` limits its speed the same way). A `scroll` has no fling to slow.
const SEARCH_SWIPE_MS: u64 = 600;

/// The scroll search's view of the device: this run's observe, swipes, clock and cancel.
struct Probe<'a, 'p> {
    port: &'a mut Port<'p>,
    method: &'a str,
    /// The run's cancel was seen during the search.
    canceled: bool,
    /// The error of the swipe a cancel cut, as the device answered it.
    cut: Option<String>,
    /// The search's `maxTime` as an instant: an observe that starts the UI server gives up there.
    ends_at: Instant,
}

impl Surface for Probe<'_, '_> {
    fn observe(&mut self) -> Result<ObserveFrame, String> {
        let message = |e: PortError| match e {
            PortError::Failed(m) | PortError::Interrupted(m) => m,
        };
        let left = self.ends_at.saturating_duration_since(Instant::now()).as_millis() as u64;
        let frame = self.port.observe_within(Some(left), "searching").map_err(|e| {
            self.canceled = self.canceled || matches!(e, PortError::Interrupted(_));
            message(e)
        })?;
        frame_of(&frame).map_err(message)
    }

    fn swipe(&mut self, mv: &Move) -> Result<(), String> {
        let mut args = json!({"gesture": {"x": mv.x, "y": mv.y, "dx": mv.dx, "dy": mv.dy}});
        if self.method == "swipe" {
            args["duration_ms"] = json!(SEARCH_SWIPE_MS);
        }
        let left = self.ends_at.saturating_duration_since(Instant::now()).as_millis() as u64;
        let sent = self.port.send_bounded(self.method, args, Some(left)).map(|_| ());
        if sent.is_err() {
            // A swipe the device refused because the run was canceled is a cancel, not a failure.
            if self.canceled() {
                self.cut = sent.as_ref().err().cloned();
            }
        }
        sent
    }

    fn now_ms(&mut self) -> u64 {
        self.port.clock.now_ms()
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.port.clock.sleep_ms(ms);
    }

    fn canceled(&mut self) -> bool {
        self.canceled = self.canceled || self.port.watch.poll();
        self.canceled
    }
}

fn no_match(selector: &Map<String, Value>) -> String {
    format!("no element matches {}", Value::Object(selector.clone()))
}

fn not_found(selector: &Map<String, Value>) -> PortError {
    PortError::Failed(no_match(selector))
}

// ---- The geometry of a frame ------------------------------------------------------------------

/// x, y, width, height in pixels.
type Rect = (i64, i64, i64, i64);

/// Where to press; `None` when no element matches, `Err` why one that does can't be pressed.
type PressPoint = Result<Option<(i64, i64)>, String>;

/// Where a `tap` on the element `query` names presses (`None`: no element matches). That is the
/// center of the node's clickable owner, or on Android its visible part, off the keyboard and any
/// window over it (`sim_a11y::android_press`, #4460); a node nothing of which shows is an `Err`
/// naming what covers it.
fn tap_point(frame: &Value, query: &Query, goal: Goal) -> PressPoint {
    let frame = ObserveFrame::from_value(frame)?;
    match pick(&frame, query, goal) {
        Ok(found) => found.tap_point(&frame).map(Some),
        Err(lookup::Error::NotFound) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// The element of [`tap_point`] for a screen reader's press: `frame` is the read this thread just made. `None`, with nothing
/// looked up, when no reader takes the touches.
fn aim_at(frame: &Value, query: &Query, goal: Goal) -> Option<Aim> {
    if reader_press::last() == Takes::No {
        return None;
    }
    let frame = ObserveFrame::from_value(frame).ok()?;
    let found = pick(&frame, query, goal).ok()?;
    Aim::of(&frame, found.window, &found.node.key)
}

fn screen_of(frame: &Value) -> Option<Rect> {
    let d = frame.get("displays")?.as_array()?.first()?;
    Some((0, 0, d.get("width")?.as_i64()?, d.get("height")?.as_i64()?))
}

/// `swipe`'s `x1, y1, x2, y2` (the finger moves by `dx, dy` about the center) or `scroll`'s
/// `x, y, dx, dy` (`dy > 0` scrolls down) from a `gesture` marker.
fn gesture_args(method: &str, args: &mut Map<String, Value>) {
    let Some(g) = args.remove("gesture") else { return };
    let n = |k: &str| g.get(k).and_then(Value::as_i64).unwrap_or(0);
    let (x, y, dx, dy) = (n("x"), n("y"), n("dx"), n("dy"));
    if method == "swipe" {
        args.insert("x1".into(), json!(x - dx / 2));
        args.insert("y1".into(), json!(y - dy / 2));
        args.insert("x2".into(), json!(x + dx / 2));
        args.insert("y2".into(), json!(y + dy / 2));
    } else {
        args.insert("x".into(), json!(x));
        args.insert("y".into(), json!(y));
        args.insert("dx".into(), json!(dx));
        args.insert("dy".into(), json!(dy));
    }
}

#[path = "plan_run_pair.rs"]
mod pair;

#[path = "plan_screens.rs"]
pub(crate) mod screens;

#[cfg(test)]
#[path = "plan_run_tests.rs"]
mod tests;
