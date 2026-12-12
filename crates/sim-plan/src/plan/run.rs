//! The plan executor (#3327): [`run`] sends each [`MappedStep`]'s calls through a [`StepPort`] and
//! answers a [`RunRecord`].
//!
//! Pure over its ports and a [`Clock`], so a test scripts both. `sim-api` implements the port with
//! its own dispatcher (#2468): a step then runs exactly as a client's call, under the run's lease.
//!
//! - A step runs its calls in order; the first failure ends the attempt. `retries: n` allows `n`
//!   more attempts, `retry_delay_ms` apart. A step's `expect` is checked against the text of the
//!   attempt's results (their compact JSON, one per call, joined by newlines); a miss is a failure.
//! - An `optional` step that still fails is recorded `skipped` and the run goes on.
//! - A required step that fails ends the run `failed`. With `screenshots_on_failure`, one capture
//!   (`screenshot`, or `observe`) goes through the step's port first; a failed capture is recorded
//!   beside the step, never as the run's error.
//! - The cancel flag is read before each step, so the step in progress finishes and is recorded,
//!   then the run ends `canceled`.
//! - A port answering [`PortError::Interrupted`] (the device went away, the lease was lost) ends
//!   the run `interrupted` with no retry. A run is never resumed: plans aren't idempotent.
//! - `${name}` in a call's strings is replaced from [`RunOptions::params`]; an unknown name stays
//!   as written. A call's [`Resolve`] is the port's to fill ([`StepPort::resolve`]).
//! - The record never holds typed text (a `type` call's `text` reads `[redacted]`) or the value of a
//!   secret parameter, in an argument or an error. A secret named by a placeholder (`${KEY}`) that
//!   no parameter answers redacts every parameter value, so a name that can't be read fails safe.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Map, Value};

use super::{Call, MappedStep, Resolve};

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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Passed,
    Failed,
    Canceled,
    Interrupted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepStatus {
    Passed,
    /// An optional step that failed.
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
    pub error: Option<String>,
    /// What the failure capture answered.
    pub capture: Option<Value>,
    pub capture_error: Option<String>,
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
    let start_ms = clock.now_ms();
    let mut record = RunRecord { outcome: Outcome::Passed, start_ms, end_ms: start_ms, steps: Vec::new(), error: None };
    for step in steps {
        if cancel.load(Ordering::SeqCst) {
            record.outcome = Outcome::Canceled;
            break;
        }
        let rec = run_step(step, opts, &redactor, ports, clock);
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

fn run_step(step: &MappedStep, opts: &RunOptions, redactor: &Redactor, ports: &mut Ports<'_>, clock: &mut dyn Clock) -> StepRecord {
    let start_ms = clock.now_ms();
    let mut rec = StepRecord {
        index: step.index,
        tool: step.tool.clone(),
        label: step.label.clone(),
        device: step.device.clone(),
        status: StepStatus::Failed,
        attempts: 0,
        start_ms,
        end_ms: start_ms,
        calls: Vec::new(),
        error: None,
        capture: None,
        capture_error: None,
    };
    let Some(port) = port_for(ports, step.device.as_deref()) else {
        rec.error = Some(format!("no port for device `{}`", step.device.as_deref().unwrap_or_default()));
        rec.end_ms = clock.now_ms();
        return rec;
    };
    let mut last: Result<(), PortError> = Ok(());
    for attempt in 0..=step.retries {
        if attempt > 0 && opts.retry_delay_ms > 0 {
            clock.sleep_ms(opts.retry_delay_ms);
        }
        rec.attempts = attempt + 1;
        rec.calls.clear();
        last = attempt_once(step, opts, redactor, port, &mut rec.calls);
        match &last {
            Ok(()) => break,
            Err(PortError::Interrupted(_)) => break,
            Err(PortError::Failed(_)) => {}
        }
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
                match port.call(opts.capture.method(), Value::Object(Map::new())) {
                    Ok(v) => rec.capture = Some(redactor.value(&v)),
                    Err(e) => rec.capture_error = Some(redactor.text(e.message())),
                }
            }
        }
    }
    rec.end_ms = clock.now_ms();
    rec
}

fn port_for<'p, 'a>(ports: &'p mut Ports<'a>, device: Option<&str>) -> Option<&'p mut (dyn StepPort + 'a)> {
    match device {
        None => Some(&mut *ports.default),
        Some(d) => ports.devices.get_mut(d).map(|p| &mut **p),
    }
}

/// One pass over a step's calls, then its `expect`.
fn attempt_once(
    step: &MappedStep,
    opts: &RunOptions,
    redactor: &Redactor,
    port: &mut dyn StepPort,
    calls: &mut Vec<CallRecord>,
) -> Result<(), PortError> {
    let mut output = Vec::new();
    for c in &step.calls {
        let args = send(c, opts, port)?;
        calls.push(CallRecord { method: c.method.to_string(), args: redactor.call_args(c.method, &args) });
        output.push(port.call(c.method, args)?.to_string());
    }
    if let Some(e) = &step.expect {
        let text = output.join("\n");
        if let Some(want) = &e.contains
            && !text.contains(want.as_str())
        {
            return Err(PortError::Failed(format!("expected the output to contain `{}`", redactor.text(want))));
        }
        if let Some(not) = &e.not_contains
            && text.contains(not.as_str())
        {
            return Err(PortError::Failed(format!("expected the output not to contain `{}`", redactor.text(not))));
        }
    }
    Ok(())
}

/// The arguments a call goes out with: placeholders filled, then the port's resolution.
fn send(c: &Call, opts: &RunOptions, port: &mut dyn StepPort) -> Result<Value, PortError> {
    let Value::Object(mut args) = substitute(&Value::Object(c.args.clone()), &opts.params) else { unreachable!("an object stays one") };
    if let Some(r) = &c.resolve {
        port.resolve(r, &mut args)?;
    }
    Ok(Value::Object(args))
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
            other => other.clone(),
        }
    }

    fn call_args(&self, method: &str, args: &Value) -> Value {
        let mut v = self.value(args);
        if method == "type"
            && let Some(t) = v.get_mut("text")
        {
            *t = Value::String(REDACTED.to_string());
        }
        v
    }
}

#[cfg(test)]
#[path = "run_tests.rs"]
mod tests;
