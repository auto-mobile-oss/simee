//! The plan executor (#3327): [`run`] sends each [`MappedStep`]'s calls through a [`StepPort`] and
//! answers a [`RunRecord`].
//!
//! Pure over its ports and a [`Clock`], so a test scripts both. `sim-api` implements the port with
//! its own dispatcher (#2468): a step then runs exactly as a client's call, under the run's lease.
//!
//! - A step runs its calls in order; the first failure ends the attempt. `retries: n` allows `n`
//!   more attempts, `retry_delay_ms` apart, none after a call whose error is `ambiguous` (it may have run). A step's `expect` is checked against the text of the
//!   attempt's results (their compact JSON, one per call, joined by newlines); a miss is a failure.
//! - A step's `expectations` are checked after its calls and `expect`, in order, through the port:
//!   `elementVisible`, `elementAbsent`, `textEquals` and `textContains` are each a [`Resolve::Wait`]
//!   (`timeoutMs`, else [`DEFAULT_EXPECTATION_TIMEOUT_MS`]). Any other `type` is recorded as not
//!   evaluated and the step goes on, as in AutoMobile. Each result is recorded beside the
//!   step's calls.
//! - `expectation: fail` inverts the step's outcome after its retries: a failure passes (recorded
//!   as `expected_failure`) and a pass fails. An interrupted step stays interrupted.
//! - An `optional` step that still fails is recorded `skipped` and the run goes on.
//! - A required step that fails ends the run `failed`. With `screenshots_on_failure`, one capture
//!   (`screenshot`, or `observe`) goes through the step's port first; a failed capture is recorded
//!   beside the step, never as the run's error.
//! - The cancel flag is read before each step, so the step in progress finishes and is recorded,
//!   then the run ends `canceled`. A port may cut the step itself (`PortError::Interrupted`: the
//!   step is `interrupted`, never `passed`, and its error says whether its calls went out).
//! - A port answering [`PortError::Interrupted`] (the device went away, the lease was lost) ends
//!   the run `interrupted` with no retry. A run is never resumed: plans aren't idempotent.
//! - `${name}` in a call's strings is replaced from [`RunOptions::params`]; an unknown name stays
//!   as written. A call's [`Resolve`] is the port's to fill ([`StepPort::resolve`]).
//! - A `criticalSection` makes the run a set of per-device tracks (below); a plan without one runs
//!   its steps in order as before.
//! - A step's `guards` (its `when:` and an included plan's `requires:`) are read before it runs,
//!   against [`RunOptions::facts`] and the output of the step that ran before it on the same
//!   device: a false one records the step `skipped` with a `skip_reason`, and no call goes out. A
//!   plan whose `requires:` ([`RunOptions::requires`]) the device doesn't satisfy ends the run
//!   `skipped` with no steps.
//! - The record never holds typed text (a call's content arguments, the list of `sim_core::redact`, read
//!   like `[redacted] (7 bytes)`) or the value of a
//!   secret parameter, in an argument or an error. A secret named by a placeholder (`${KEY}`) that
//!   no parameter answers redacts every parameter value, so a name that can't be read fails safe.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Map, Value, json};

use std::collections::VecDeque;

use sim_core::broker::requirement::Requirement;

use super::cond::{DeviceFacts, Guard, When, check_requirement};
use super::{Call, MappedStep, Resolve, Shown};

/// How long an `elementVisible` expectation waits without a `timeoutMs`: AutoMobile's default for
/// `observe`'s `waitFor`, which it runs an expectation through.
pub const DEFAULT_EXPECTATION_TIMEOUT_MS: u64 = 5000;

/// What redaction leaves in place of a value.
pub const REDACTED: &str = "[redacted]";

/// Why a port call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortError {
    /// The call failed; the step may be retried.
    Failed(String),
    /// The run can't go on (the device is gone, the lease is lost): it ends `interrupted`.
    Interrupted(String),
}

impl PortError {
    fn message(&self) -> &str {
        match self {
            PortError::Failed(m) | PortError::Interrupted(m) => m,
        }
    }
}

/// What a step's calls go through: one port per device.
pub trait StepPort {
    /// Call one `sim-api` method.
    fn call(&mut self, method: &str, args: Value) -> Result<Value, PortError>;

    /// Fill `args` from what the device shows (the element a selector finds, the screen's size)
    /// before the call goes out. The default fills nothing.
    fn resolve(&mut self, _resolve: &Resolve, _args: &mut Map<String, Value>) -> Result<(), PortError> {
        Ok(())
    }

    /// Told once before a step's first attempt: a port that counts what the step has sent (across
    /// its retries and its calls) starts again. The default ignores it.
    fn step_started(&mut self) {}

    /// Told after a step of the plan passed: a port that checks the screen the step left answers an
    /// error when it isn't the one it should be, and the step failed (#5476). Never asked again for a
    /// retry: the step itself worked. The default checks nothing.
    fn step_passed(&mut self, _step: &MappedStep, _redact: &dyn Fn(&str) -> String) -> Result<(), PortError> {
        Ok(())
    }

    /// The failure capture (`method` is the [`Capture`]'s): a read whose own failure never fails
    /// the run. The default is a plain call.
    fn capture(&mut self, method: &str) -> Result<Value, PortError> {
        self.call(method, Value::Object(Map::new()))
    }

    /// Told before each call of a step which calls come just before and after it in the same step
    /// (their methods): a port that does something around a call (waits, reads, retries) needs to
    /// know it is one of a gesture's taps, such as a double tap's two, which must go out inside the
    /// platform's double-tap window. The default ignores it.
    fn surrounded_by(&mut self, _previous: Option<&str>, _next: Option<&str>) {}

    /// Runs a swipe or scroll that has a `lookFor` (#4461): the port sends as many `method` swipes
    /// as it takes for the element to show, and answers what the step answers. `resolve` is the
    /// call's [`Resolve::Gesture`]. The default can't search, and says so.
    fn search(&mut self, _method: &str, _resolve: &Resolve) -> Searched {
        Searched {
            outcome: Err(PortError::Failed("this device can't run `lookFor`: it has no way to scroll and read the screen".into())),
            swipes: 0,
        }
    }
}

/// What a `lookFor` search did: how many swipes it sent (the record shows one call with that count,
/// not one per swipe, whether the search found the element or not), and the step's answer or why it
/// has none.
#[derive(Debug, Clone, PartialEq)]
pub struct Searched {
    pub outcome: Result<Value, PortError>,
    pub swipes: u32,
}

/// Time, injected so a test runs on a clock it moves.
pub trait Clock {
    /// Milliseconds on a monotonic clock.
    fn now_ms(&mut self) -> u64;
    fn sleep_ms(&mut self, ms: u64);
}

/// The ports of a run: the default one and one per device label a plan declares.
pub struct Ports<'a> {
    pub default: &'a mut dyn StepPort,
    pub devices: BTreeMap<String, &'a mut dyn StepPort>,
}

/// What a failure captures through the port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Capture {
    #[default]
    Screenshot,
    Observe,
}

impl Capture {
    fn method(self) -> &'static str {
        match self {
            Capture::Screenshot => "screenshot",
            Capture::Observe => "observe",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    /// Values for `${name}` placeholders.
    pub params: BTreeMap<String, String>,
    /// The plan's `secretParameters`.
    pub secret_parameters: Vec<String>,
    /// Capture once through the failing step's port (`screenshots: on_failure`).
    pub screenshots_on_failure: bool,
    pub capture: Capture,
    /// Wait between a failed attempt and the next.
    pub retry_delay_ms: u64,
    /// What the run knows of its device, for `when:` and `requires:`.
    pub facts: DeviceFacts,
    /// The plan's `requires:`.
    pub requires: Option<Requirement>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Passed,
    Failed,
    Canceled,
    Interrupted,
    /// The device doesn't satisfy the plan's `requires:`: nothing ran.
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepStatus {
    Passed,
    /// An optional step that failed, or a step under a false guard (`skip_reason`).
    Skipped,
    Failed,
    Interrupted,
}

/// One call as sent, redacted.
#[derive(Debug, Clone, PartialEq)]
pub struct CallRecord {
    pub method: String,
    pub args: Value,
}

/// One expectation's result.
#[derive(Debug, Clone, PartialEq)]
pub struct ExpectationRecord {
    /// A short description: the type and its selector.
    pub label: String,
    pub passed: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StepRecord {
    pub index: usize,
    pub tool: String,
    pub label: Option<String>,
    pub device: Option<String>,
    pub status: StepStatus,
    pub attempts: u32,
    pub start_ms: u64,
    pub end_ms: u64,
    /// The last attempt's calls.
    pub calls: Vec<CallRecord>,
    /// The last attempt's expectations, up to the first that failed.
    pub expectations: Vec<ExpectationRecord>,
    /// The step had `expectation: fail` and failed, so it passed.
    pub expected_failure: bool,
    pub error: Option<String>,
    /// What the failure capture answered.
    pub capture: Option<Value>,
    pub capture_error: Option<String>,
    /// A `criticalSection`'s wait, hold and nested steps.
    pub section: Option<SectionRecord>,
    /// Why a step that didn't run was skipped: a false `when:` or an unmet `requires:`.
    pub skip_reason: Option<String>,
    /// The included plan file the step came from; `None` for the plan itself.
    pub source: Option<String>,
    /// The step's parameters nothing read ([`MappedStep::ignored`]): the step ran without them.
    pub ignored: Vec<String>,
}

/// One device's pass through a `criticalSection`.
#[derive(Debug, Clone, PartialEq)]
pub struct SectionRecord {
    pub lock: String,
    pub device_count: u32,
    /// From arriving at the barrier to holding the lock; the whole `timeout` when it ran out.
    pub wait_ms: u64,
    /// From holding the lock to letting it go.
    pub hold_ms: u64,
    /// The nested steps that ran, in order; `index` is the position in the section.
    pub steps: Vec<StepRecord>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunRecord {
    pub outcome: Outcome,
    pub start_ms: u64,
    pub end_ms: u64,
    pub steps: Vec<StepRecord>,
    /// Why a failed or interrupted run ended.
    pub error: Option<String>,
}

/// Run `steps` to the end, the first required failure, a cancel or an interruption.
pub fn run(steps: &[MappedStep], opts: &RunOptions, ports: &mut Ports<'_>, clock: &mut dyn Clock, cancel: &AtomicBool) -> RunRecord {
    let redactor = Redactor::new(opts);
    if let Some(req) = &opts.requires
        && let Err(why) = check_requirement(req, &opts.facts)
    {
        let now = clock.now_ms();
        let error = Some(format!("the plan requires {why}"));
        return RunRecord { outcome: Outcome::Skipped, start_ms: now, end_ms: now, steps: Vec::new(), error };
    }
    if steps.iter().any(|s| s.section.is_some()) {
        return run_tracks(steps, opts, &redactor, ports, clock, cancel);
    }
    let start_ms = clock.now_ms();
    let mut record = RunRecord { outcome: Outcome::Passed, start_ms, end_ms: start_ms, steps: Vec::new(), error: None };
    let mut last = String::new();
    for step in steps {
        if cancel.load(Ordering::SeqCst) {
            record.outcome = Outcome::Canceled;
            break;
        }
        let rec = run_checked(step, opts, &redactor, ports, clock, &mut last);
        let status = rec.status;
        if status == StepStatus::Failed || status == StepStatus::Interrupted {
            record.error = rec.error.as_ref().map(|e| format!("step {} `{}`: {e}", step.index + 1, step.tool));
        }
        record.steps.push(rec);
        match status {
            StepStatus::Failed => {
                record.outcome = Outcome::Failed;
                break;
            }
            StepStatus::Interrupted => {
                record.outcome = Outcome::Interrupted;
                break;
            }
            StepStatus::Passed | StepStatus::Skipped => {}
        }
    }
    // A cancel that arrived during the last step has nothing left to stop.
    record.end_ms = clock.now_ms();
    record
}

/// Where a device's track stands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TrackState {
    Ready,
    /// At a section's barrier, until `deadline_ms`.
    Waiting {
        deadline_ms: u64,
    },
    /// Past the barrier, in line for the lock.
    Queued,
    Done,
}

struct Track<'a> {
    device: Option<String>,
    steps: Vec<&'a MappedStep>,
    next: usize,
    state: TrackState,
    /// When the track reached its section.
    arrived_ms: u64,
    /// The output of the last step the track ran, for `when: {contains}`.
    last_output: String,
}

/// The longest a barrier wait sleeps before the run looks at its cancel flag again.
const CANCEL_SLICE_MS: u64 = 250;

/// The run of a plan with `criticalSection` steps (AutoMobile's coordinator, `c3d9a7e29f`): each
/// device's steps are a track. A track that reaches a section waits until `deviceCount` tracks
/// have reached a section with that lock, or its `timeout` fails it; the lock then admits one
/// track at a time, in arrival order, and the track runs the section's steps while it holds it.
///
/// This runs on one thread: a port is `&mut` and not `Send`, so tracks take turns instead. Of the
/// tracks that can go on, the one whose next step is first in the plan runs it, so a plan
/// without waiting runs in plan order, and a track that waits lets the others pass. A section runs
/// to its end once admitted (nothing else can use its lock meanwhile), so a holder never overlaps
/// another. When every track waits or is done, the clock moves to the earliest deadline.
///
/// A failed track ends alone: its lock is released, and the other tracks go on and the run ends
/// `failed`. A cancel, read before each turn, and an interruption end the whole run.
fn run_tracks(
    steps: &[MappedStep],
    opts: &RunOptions,
    redactor: &Redactor,
    ports: &mut Ports<'_>,
    clock: &mut dyn Clock,
    cancel: &AtomicBool,
) -> RunRecord {
    let start_ms = clock.now_ms();
    let mut record = RunRecord { outcome: Outcome::Passed, start_ms, end_ms: start_ms, steps: Vec::new(), error: None };
    let mut tracks: Vec<Track> = Vec::new();
    for step in steps {
        match tracks.iter_mut().find(|t| t.device == step.device) {
            Some(t) => t.steps.push(step),
            None => tracks.push(Track {
                device: step.device.clone(),
                steps: vec![step],
                next: 0,
                state: TrackState::Ready,
                arrived_ms: 0,
                last_output: String::new(),
            }),
        }
    }
    // The tracks at each lock's barrier, in arrival order, and those past it waiting for the lock.
    let mut arrived: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut queue: VecDeque<usize> = VecDeque::new();
    let mut canceled = false;
    loop {
        if tracks.iter().all(|t| t.state == TrackState::Done) {
            break;
        }
        if cancel.load(Ordering::SeqCst) {
            canceled = true;
            break;
        }
        let now = clock.now_ms();
        // A track whose wait ran out fails and leaves the barrier.
        let timed_out: Vec<usize> =
            (0..tracks.len()).filter(|&i| matches!(tracks[i].state, TrackState::Waiting { deadline_ms } if deadline_ms <= now)).collect();
        for &i in &timed_out {
            let step = tracks[i].steps[tracks[i].next];
            let section = step.section.as_ref().expect("a waiting track is at a section");
            let at_lock = arrived.get_mut(&section.lock).expect("a waiting track has arrived");
            let count = at_lock.len();
            at_lock.retain(|&t| t != i);
            let error = format!(
                "timed out waiting for criticalSection `{}`: {count}/{} devices arrived after {}ms; the missing devices may have failed or never reached it",
                section.lock, section.device_count, section.timeout_ms
            );
            let mut rec = new_record(step, tracks[i].arrived_ms);
            rec.error = Some(error);
            rec.end_ms = now;
            rec.section = Some(SectionRecord {
                lock: section.lock.clone(),
                device_count: section.device_count,
                wait_ms: now - tracks[i].arrived_ms,
                hold_ms: 0,
                steps: Vec::new(),
            });
            // Like a failure inside the section: an optional section is skipped and its track goes on.
            if step.optional {
                rec.status = StepStatus::Skipped;
                advance(&mut tracks[i]);
            } else {
                tracks[i].state = TrackState::Done;
                note_failure(&mut record, step, &rec);
            }
            record.steps.push(rec);
        }
        if !timed_out.is_empty() {
            continue;
        }
        if let Some(i) = queue.pop_front() {
            let step = tracks[i].steps[tracks[i].next];
            let rec = run_section(step, tracks[i].arrived_ms, opts, redactor, ports, clock, &mut tracks[i].last_output);
            let status = rec.status;
            if matches!(status, StepStatus::Failed | StepStatus::Interrupted) {
                note_failure(&mut record, step, &rec);
            }
            record.steps.push(rec);
            match status {
                StepStatus::Interrupted => {
                    record.outcome = Outcome::Interrupted;
                    break;
                }
                StepStatus::Failed => tracks[i].state = TrackState::Done,
                StepStatus::Passed | StepStatus::Skipped => advance(&mut tracks[i]),
            }
            continue;
        }
        let ready =
            (0..tracks.len()).filter(|&i| tracks[i].state == TrackState::Ready).min_by_key(|&i| tracks[i].steps[tracks[i].next].index);
        let Some(i) = ready else {
            // Everything left waits at a barrier: nothing can arrive, so time must run out.
            let next_deadline = tracks
                .iter()
                .filter_map(|t| if let TrackState::Waiting { deadline_ms } = t.state { Some(deadline_ms) } else { None })
                .min();
            match next_deadline {
                // In slices, so a cancel is seen within one slice of a long wait.
                Some(d) => clock.sleep_ms(d.saturating_sub(now).clamp(1, CANCEL_SLICE_MS)),
                None => break,
            }
            continue;
        };
        let step = tracks[i].steps[tracks[i].next];
        if let Some(why) = unmet(step, opts, &tracks[i].last_output) {
            record.steps.push(skipped_record(step, now, &why, redactor));
            advance(&mut tracks[i]);
            continue;
        }
        if let Some(section) = &step.section {
            tracks[i].arrived_ms = now;
            let at_lock = arrived.entry(section.lock.clone()).or_default();
            at_lock.push(i);
            if at_lock.len() as u64 >= u64::from(section.device_count) {
                for t in std::mem::take(at_lock) {
                    tracks[t].state = TrackState::Queued;
                    queue.push_back(t);
                }
            } else {
                tracks[i].state = TrackState::Waiting { deadline_ms: now.saturating_add(section.timeout_ms) };
            }
            continue;
        }
        let rec = run_checked(step, opts, redactor, ports, clock, &mut tracks[i].last_output);
        let status = rec.status;
        if matches!(status, StepStatus::Failed | StepStatus::Interrupted) {
            note_failure(&mut record, step, &rec);
        }
        record.steps.push(rec);
        match status {
            StepStatus::Interrupted => {
                record.outcome = Outcome::Interrupted;
                break;
            }
            StepStatus::Failed => tracks[i].state = TrackState::Done,
            StepStatus::Passed | StepStatus::Skipped => advance(&mut tracks[i]),
        }
    }
    if record.outcome == Outcome::Passed {
        if canceled {
            record.outcome = Outcome::Canceled;
        } else if record.steps.iter().any(|s| s.status == StepStatus::Failed) {
            record.outcome = Outcome::Failed;
        }
    }
    record.end_ms = clock.now_ms();
    record
}

fn advance(t: &mut Track) {
    t.next += 1;
    t.state = if t.next < t.steps.len() { TrackState::Ready } else { TrackState::Done };
}

/// The run's error is the first failure's.
fn note_failure(record: &mut RunRecord, step: &MappedStep, rec: &StepRecord) {
    if record.error.is_none() {
        record.error = rec.error.as_ref().map(|e| format!("step {} `{}`: {e}", step.index + 1, step.tool));
    }
}

/// A section's steps, run while its track holds the lock. The first required failure ends the
/// section and releases the lock (the track fails); an interruption ends it too.
fn run_section(
    step: &MappedStep,
    arrived_ms: u64,
    opts: &RunOptions,
    redactor: &Redactor,
    ports: &mut Ports<'_>,
    clock: &mut dyn Clock,
    last: &mut String,
) -> StepRecord {
    let section = step.section.as_ref().expect("a section step");
    let admitted_ms = clock.now_ms();
    let mut rec = new_record(step, arrived_ms);
    rec.attempts = 1;
    let mut status = StepStatus::Passed;
    let mut nested = Vec::new();
    for sub in &section.steps {
        if let Some(why) = unmet(sub, opts, last) {
            nested.push(skipped_record(sub, clock.now_ms(), &why, redactor));
            continue;
        }
        let r = run_step(sub, opts, redactor, ports, clock, last);
        let s = r.status;
        if matches!(s, StepStatus::Failed | StepStatus::Interrupted) {
            rec.error =
                r.error.as_ref().map(|e| format!("steps[{}] `{}` in criticalSection `{}`: {e}", sub.index + 1, sub.tool, section.lock));
            status = s;
        }
        nested.push(r);
        if status != StepStatus::Passed {
            break;
        }
    }
    let end_ms = clock.now_ms();
    rec.status = match status {
        StepStatus::Failed if step.optional => StepStatus::Skipped,
        other => other,
    };
    rec.end_ms = end_ms;
    rec.section = Some(SectionRecord {
        lock: section.lock.clone(),
        device_count: section.device_count,
        wait_ms: admitted_ms - arrived_ms,
        hold_ms: end_ms - admitted_ms,
        steps: nested,
    });
    rec
}

fn new_record(step: &MappedStep, start_ms: u64) -> StepRecord {
    StepRecord {
        index: step.index,
        tool: step.tool.clone(),
        label: step.label.clone(),
        device: step.device.clone(),
        status: StepStatus::Failed,
        attempts: 0,
        start_ms,
        end_ms: start_ms,
        calls: Vec::new(),
        expectations: Vec::new(),
        expected_failure: false,
        error: None,
        capture: None,
        capture_error: None,
        section: None,
        skip_reason: None,
        source: step.source.clone(),
        ignored: step.ignored.clone(),
    }
}

/// Why a step's guards keep it from running, or `None` when they all hold. A guard with a `${name}`
/// that has no value keeps nothing back here: the step runs into [`no_value`], which fails it.
fn unmet(step: &MappedStep, opts: &RunOptions, last: &str) -> Option<String> {
    if guard_without_value(step, &opts.params).is_some() {
        return None;
    }
    step.guards.iter().find_map(|g| match g {
        Guard::When(w) => {
            let text = |t: &Option<String>| t.as_ref().map(|t| fill(t, &opts.params));
            let w = When { contains: text(&w.contains), not_contains: text(&w.not_contains), ..w.clone() };
            Guard::When(w).unmet(&opts.facts, last)
        }
        Guard::Requires { .. } => g.unmet(&opts.facts, last),
    })
}

/// The first `${name}` of a step's `when` texts that no parameter fills.
fn guard_without_value(step: &MappedStep, params: &BTreeMap<String, String>) -> Option<String> {
    let mut whens = step.guards.iter().filter_map(|g| if let Guard::When(w) = g { Some(w) } else { None });
    whens.find_map(|w| w.texts().find_map(|t| first_unfilled(t, params)))
}

/// The record of a step that did not run.
fn skipped_record(step: &MappedStep, now: u64, why: &str, redactor: &Redactor) -> StepRecord {
    let mut rec = new_record(step, now);
    rec.status = StepStatus::Skipped;
    rec.skip_reason = Some(redactor.text(why));
    rec
}

fn run_step(
    step: &MappedStep,
    opts: &RunOptions,
    redactor: &Redactor,
    ports: &mut Ports<'_>,
    clock: &mut dyn Clock,
    last_output: &mut String,
) -> StepRecord {
    let start_ms = clock.now_ms();
    if let Some(why) = unmet(step, opts, last_output) {
        return skipped_record(step, start_ms, &why, redactor);
    }
    let mut rec = new_record(step, start_ms);
    let Some(port) = port_for(ports, step.device.as_deref()) else {
        rec.error = Some(format!("no port for device `{}`", step.device.as_deref().unwrap_or_default()));
        rec.end_ms = clock.now_ms();
        return rec;
    };
    let mut last: Result<(), PortError> = Ok(());
    port.step_started();
    for attempt in 0..=step.retries {
        if attempt > 0 && opts.retry_delay_ms > 0 {
            clock.sleep_ms(opts.retry_delay_ms);
        }
        rec.attempts = attempt + 1;
        rec.calls.clear();
        rec.expectations.clear();
        last = attempt_once(step, opts, redactor, port, &mut rec.calls, &mut rec.expectations, last_output);
        match &last {
            Ok(()) => break,
            Err(PortError::Interrupted(_)) => break,
            // The call may have run: sent again it could press twice.
            Err(PortError::Failed(why)) if why.starts_with(AMBIGUOUS) => break,
            Err(PortError::Failed(_)) => {}
        }
    }
    if step.expect_fail {
        last = match last {
            Ok(()) => Err(PortError::Failed("the step was expected to fail but passed".to_string())),
            Err(PortError::Failed(m)) => {
                // The failure that was expected stays on the record, beside a passed status.
                rec.expected_failure = true;
                rec.error = Some(redactor.text(&m));
                Ok(())
            }
            interrupted => interrupted,
        };
    }
    match last {
        Ok(()) => rec.status = StepStatus::Passed,
        Err(e) => {
            rec.error = Some(redactor.text(e.message()));
            rec.status = match e {
                PortError::Interrupted(_) => StepStatus::Interrupted,
                PortError::Failed(_) if step.optional => StepStatus::Skipped,
                PortError::Failed(_) => StepStatus::Failed,
            };
            if rec.status == StepStatus::Failed && opts.screenshots_on_failure {
                match port.capture(opts.capture.method()) {
                    Ok(v) => rec.capture = Some(redactor.value(&v)),
                    Err(e) => rec.capture_error = Some(redactor.text(e.message())),
                }
            }
        }
    }
    rec.end_ms = clock.now_ms();
    rec
}

/// How a call's error starts when the call may have run (the API's `ambiguous` code).
const AMBIGUOUS: &str = "ambiguous: ";

/// A step of the plan itself, and what its port says of the screen it left.
fn run_checked(
    step: &MappedStep,
    opts: &RunOptions,
    redactor: &Redactor,
    ports: &mut Ports<'_>,
    clock: &mut dyn Clock,
    last_output: &mut String,
) -> StepRecord {
    let mut rec = run_step(step, opts, redactor, ports, clock, last_output);
    if rec.status == StepStatus::Passed
        && let Some(port) = port_for(ports, step.device.as_deref())
    {
        if let Err(e) = port.step_passed(step, &|s| redactor.text(s)) {
            rec.status = if matches!(e, PortError::Interrupted(_)) { StepStatus::Interrupted } else { StepStatus::Failed };
            rec.error = Some(redactor.text(e.message()));
        }
        rec.end_ms = clock.now_ms();
    }
    rec
}

fn port_for<'p, 'a>(ports: &'p mut Ports<'a>, device: Option<&str>) -> Option<&'p mut (dyn StepPort + 'a)> {
    match device {
        None => Some(&mut *ports.default),
        Some(d) => ports.devices.get_mut(d).map(|p| &mut **p),
    }
}

/// One pass over a step's calls, then its `expect` and its `expectations`.
fn attempt_once(
    step: &MappedStep,
    opts: &RunOptions,
    redactor: &Redactor,
    port: &mut dyn StepPort,
    calls: &mut Vec<CallRecord>,
    results: &mut Vec<ExpectationRecord>,
    last_output: &mut String,
) -> Result<(), PortError> {
    if let Some(name) = no_value(step, &opts.params) {
        return Err(PortError::Failed(format!("`${{{name}}}` has no value: give `{name}` in the run's parameters")));
    }
    let mut output = Vec::new();
    for (i, c) in step.calls.iter().enumerate() {
        port.surrounded_by(i.checked_sub(1).map(|j| step.calls[j].method), step.calls.get(i + 1).map(|n| n.method));
        if let Some(Resolve::Gesture { look_for: Some(_), .. }) = &c.resolve {
            let r = filled(c.resolve.as_ref().expect("a gesture"), &opts.params);
            let found = port.search(c.method, &r);
            let Resolve::Gesture { direction, look_for, .. } = &r else { unreachable!("filled keeps the variant") };
            // The record shows what was tried, found or not, with a secret in `lookFor` redacted.
            let args = json!({"direction": direction, "lookFor": look_for, "swipes": found.swipes});
            calls.push(CallRecord { method: c.method.to_string(), args: redactor.call_args(c.method, &args) });
            output.push(found.outcome?.to_string());
            continue;
        }
        let args = send(c, opts, port)?;
        calls.push(CallRecord { method: c.method.to_string(), args: redactor.call_args(c.method, &args) });
        output.push(port.call(c.method, args)?.to_string());
    }
    *last_output = output.join("\n");
    if let Some(e) = &step.expect {
        let text = output.join("\n");
        let filled = |t: &Option<String>| t.as_ref().map(|t| fill(t, &opts.params));
        if let Some(want) = filled(&e.contains)
            && !text.contains(want.as_str())
        {
            return Err(PortError::Failed(format!("expected the output to contain `{}`", redactor.text(&want))));
        }
        if let Some(not) = filled(&e.not_contains)
            && text.contains(not.as_str())
        {
            return Err(PortError::Failed(format!("expected the output not to contain `{}`", redactor.text(&not))));
        }
    }
    for expectation in &step.expectations {
        let value = substitute(expectation, &opts.params);
        let label = describe(&value);
        let outcome = check_expectation(&value, port);
        let error = match &outcome {
            Ok(()) => None,
            Err(e) => Some(redactor.text(&e.to_string_with(&label))),
        };
        results.push(ExpectationRecord { label: redactor.text(&label), passed: outcome.is_ok(), error });
        match outcome {
            Ok(()) => {}
            Err(ExpectationError::Unsupported(_)) => {}
            Err(ExpectationError::Unmet(_) | ExpectationError::Invalid(_)) => {
                let n = results.len();
                let msg = results[n - 1].error.clone().unwrap_or_default();
                return Err(PortError::Failed(format!("expectation {}/{} {msg}", n, step.expectations.len())));
            }
            Err(ExpectationError::Port(e)) => return Err(e),
        }
    }
    Ok(())
}

enum ExpectationError {
    /// The device doesn't show what the expectation wants.
    Unmet(String),
    /// The expectation is malformed.
    Invalid(String),
    /// Its type is one nothing evaluates: noted, and the step goes on.
    Unsupported(String),
    /// The port failed for a reason that ends the run.
    Port(PortError),
}

impl ExpectationError {
    fn to_string_with(&self, label: &str) -> String {
        match self {
            ExpectationError::Unmet(m) => format!("(`{label}`) failed: {m}"),
            ExpectationError::Invalid(m) => format!("(`{label}`) can't be checked: {m}"),
            ExpectationError::Unsupported(m) => format!("(`{label}`) was not evaluated: {m}"),
            ExpectationError::Port(e) => format!("(`{label}`) failed: {}", e.message()),
        }
    }
}

/// `type` and the selector's pairs, for the record and its messages.
fn describe(v: &Value) -> String {
    let Some(o) = v.as_object() else { return v.to_string() };
    let mut out = o.get("type").and_then(Value::as_str).unwrap_or("(no type)").to_string();
    if let Some(sel) = o.get("selector").and_then(Value::as_object) {
        for (k, v) in sel {
            out.push_str(&format!(" {k}={v}"));
        }
    }
    if let Some(text) = o.get("text") {
        out.push_str(&format!(" text={text}"));
    }
    out
}

/// Check one expectation through the port.
fn check_expectation(v: &Value, port: &mut dyn StepPort) -> Result<(), ExpectationError> {
    let Some(o) = v.as_object() else { return Err(ExpectationError::Invalid("an expectation is a mapping with a `type`".into())) };
    let Some(kind) = o.get("type").and_then(Value::as_str) else {
        return Err(ExpectationError::Invalid("an expectation needs a string `type`".into()));
    };
    match kind {
        "elementVisible" | "elementAbsent" | "textEquals" | "textContains" => {
            let by_text = kind.starts_with("text");
            let selector = match o.get("selector") {
                Some(Value::Object(m)) if by_text || !m.is_empty() => m.clone(),
                None if by_text => Map::new(),
                _ => return Err(ExpectationError::Invalid(format!("`{kind}` needs a `selector` mapping"))),
            };
            let mut shown = None;
            if by_text {
                if selector.contains_key("text") {
                    return Err(ExpectationError::Invalid(format!("`{kind}` takes the expected value in `text`, not `selector.text`")));
                }
                let Some(text) = o.get("text").and_then(Value::as_str).filter(|t| !t.is_empty()) else {
                    return Err(ExpectationError::Invalid(format!("`{kind}` needs a non-empty `text`")));
                };
                shown = Some(Shown { text: text.to_owned(), exact: kind == "textEquals" });
            }
            let gone = kind == "elementAbsent";
            let timeout_ms = match o.get("timeoutMs") {
                None => DEFAULT_EXPECTATION_TIMEOUT_MS,
                Some(t) => t.as_u64().ok_or_else(|| ExpectationError::Invalid("`timeoutMs` is a number of milliseconds".into()))?,
            };
            match port.resolve(&Resolve::Wait { selector, timeout_ms, gone, shown }, &mut Map::new()) {
                Ok(()) => Ok(()),
                Err(PortError::Failed(m)) => {
                    let still = if gone { "still visible" } else { "not visible" };
                    Err(ExpectationError::Unmet(format!("{still} after {timeout_ms}ms: {m}")))
                }
                Err(e @ PortError::Interrupted(_)) => Err(ExpectationError::Port(e)),
            }
        }
        other => Err(ExpectationError::Unsupported(format!(
            "type `{other}` is not supported (supported: elementVisible, elementAbsent, textEquals, textContains)"
        ))),
    }
}

/// The first `${name}` in what a step sends or checks that no parameter fills (#4855): the step would
/// type or look for the placeholder itself.
fn no_value(step: &MappedStep, params: &BTreeMap<String, String>) -> Option<String> {
    let map = |m: &Map<String, Value>| m.values().find_map(|v| unfilled(v, params));
    step.calls
        .iter()
        .find_map(|c| {
            map(&c.args).or_else(|| match c.resolve.as_ref()? {
                Resolve::Element { selector, .. } | Resolve::Wait { selector, .. } | Resolve::ShapeBounds { selector } => map(selector),
                Resolve::Gesture { direction, container, look_for, .. } => {
                    first_unfilled(direction, params).or_else(|| container.iter().chain(look_for).find_map(map))
                }
                // Numbers of the screen's size: `args` holds them.
                Resolve::Points { .. } => None,
            })
        })
        .or_else(|| step.expectations.iter().find_map(|e| unfilled(e, params)))
        .or_else(|| step.expect.iter().flat_map(|e| e.contains.iter().chain(&e.not_contains)).find_map(|t| first_unfilled(t, params)))
        .or_else(|| guard_without_value(step, params))
}

fn unfilled(v: &Value, params: &BTreeMap<String, String>) -> Option<String> {
    match v {
        Value::String(s) => first_unfilled(s, params),
        Value::Array(a) => a.iter().find_map(|x| unfilled(x, params)),
        Value::Object(o) => o.values().find_map(|x| unfilled(x, params)),
        _ => None,
    }
}

/// The first placeholder of `s` named like a parameter (letters, digits, `_`, `-` and `.`) with no value.
fn first_unfilled(s: &str, params: &BTreeMap<String, String>) -> Option<String> {
    s.split("${").skip(1).filter_map(|tail| tail.split_once('}')).map(|(name, _)| name).find_map(|name| {
        let named = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
        (named && !params.contains_key(name)).then(|| name.to_owned())
    })
}

/// The arguments a call goes out with: placeholders filled, then the port's resolution.
fn send(c: &Call, opts: &RunOptions, port: &mut dyn StepPort) -> Result<Value, PortError> {
    let Value::Object(mut args) = substitute(&Value::Object(c.args.clone()), &opts.params) else { unreachable!("an object stays one") };
    if let Some(r) = &c.resolve {
        port.resolve(&filled(r, &opts.params), &mut args)?;
    }
    Ok(Value::Object(args))
}

/// What the port resolves (an element's selector, a gesture's `direction`, `container` and `lookFor`)
/// with its `${name}` placeholders filled.
fn filled(r: &Resolve, params: &BTreeMap<String, String>) -> Resolve {
    let map = |m: &Map<String, Value>| match substitute(&Value::Object(m.clone()), params) {
        Value::Object(o) => o,
        _ => unreachable!("an object stays one"),
    };
    match r {
        Resolve::Element { selector, stable, retry, checked, field, search_ms } => Resolve::Element {
            selector: map(selector),
            stable: *stable,
            retry: *retry,
            checked: *checked,
            field: *field,
            search_ms: *search_ms,
        },
        Resolve::Wait { selector, timeout_ms, gone, shown } => Resolve::Wait {
            selector: map(selector),
            timeout_ms: *timeout_ms,
            gone: *gone,
            shown: shown.as_ref().map(|s| Shown { text: fill(&s.text, params), exact: s.exact }),
        },
        Resolve::ShapeBounds { selector } => Resolve::ShapeBounds { selector: map(selector) },
        Resolve::Points { space } => Resolve::Points { space: *space },
        Resolve::Gesture { direction, container, screen, look_for, max_swipes, max_time_ms, max_unchanged } => Resolve::Gesture {
            direction: fill(direction, params),
            container: container.as_ref().map(map),
            screen: *screen,
            look_for: look_for.as_ref().map(map),
            max_swipes: *max_swipes,
            max_time_ms: *max_time_ms,
            max_unchanged: *max_unchanged,
        },
    }
}

/// `v` with each `${name}` of a string replaced by its parameter.
fn substitute(v: &Value, params: &BTreeMap<String, String>) -> Value {
    match v {
        Value::String(s) => Value::String(fill(s, params)),
        Value::Array(a) => Value::Array(a.iter().map(|x| substitute(x, params)).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), substitute(x, params))).collect()),
        other => other.clone(),
    }
}

fn fill(s: &str, params: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("${") {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 2..];
        match tail.find('}') {
            Some(j) => {
                match params.get(&tail[..j]) {
                    Some(v) => out.push_str(v),
                    None => out.push_str(&rest[i..i + 3 + j]),
                }
                rest = &tail[j + 1..];
            }
            None => {
                out.push_str(&rest[i..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// Removes typed text and secret values from what the record keeps.
struct Redactor {
    secrets: Vec<String>,
}

impl Redactor {
    fn new(opts: &RunOptions) -> Self {
        let mut secrets = Vec::new();
        let mut all = false;
        for name in &opts.secret_parameters {
            // A name written as a placeholder names its key through another parameter.
            let key = name
                .strip_prefix("${")
                .and_then(|n| n.strip_suffix('}'))
                .map_or(Some(name.as_str()), |k| opts.params.get(k).map(String::as_str));
            match key.and_then(|k| opts.params.get(k)) {
                Some(v) => secrets.push(v.clone()),
                None => all = true,
            }
        }
        if all {
            secrets.extend(opts.params.values().cloned());
        }
        secrets.retain(|s| !s.is_empty());
        // Longest first, so a secret holding another is replaced whole.
        secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        secrets.dedup();
        Redactor { secrets }
    }

    fn text(&self, s: &str) -> String {
        self.secrets.iter().fold(s.to_string(), |acc, v| acc.replace(v.as_str(), REDACTED))
    }

    fn value(&self, v: &Value) -> Value {
        match v {
            Value::String(s) => Value::String(self.text(s)),
            Value::Array(a) => Value::Array(a.iter().map(|x| self.value(x)).collect()),
            Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), self.value(x))).collect()),
            // A parameter that fills a number or a flag is one by now (#5124).
            Value::Number(_) | Value::Bool(_) if self.secrets.iter().any(|s| s.trim().parse::<Value>().is_ok_and(|s| s == *v)) => {
                Value::String(REDACTED.to_string())
            }
            other => other.clone(),
        }
    }

    fn call_args(&self, method: &str, args: &Value) -> Value {
        // The same list as the audit log's and a recording's export, so a method's typed or
        // delivered text stays out of the record whichever step made the call.
        let mut v = self.value(args);
        if let Some(fields) = v.as_object_mut() {
            for name in sim_core::redact::content_fields(method) {
                if let Some(field) = fields.get_mut(*name).filter(|f| !f.is_null()) {
                    *field = Value::String(REDACTED.to_string());
                }
            }
        }
        v
    }
}

#[cfg(test)]
#[path = "run_tests.rs"]
mod tests;
