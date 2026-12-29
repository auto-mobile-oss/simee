//! The Tests pane's view model (#3440): the runs of `plan_run` on a device, read from
//! `plan_status` answers, each with its status, per-step results and timings, the failure
//! artifacts to open and the plan to export as YAML. Pure: no Rune, no device, no clock; the view
//! that draws [`TestsPane::rows`], [`TestsPane::steps`] and [`TestsPane::text`] sits beside it.
//!
//! - **Runs** are added by [`TestsPane::push_status`], one `plan_status` (or `plan_run`) answer
//!   each. A run the pane already has is replaced, so polling a running run updates its row in
//!   place and its selection stays.
//! - **Timings** per step: the offset from the run's first step, the duration and the attempts.
//!   A step's times are the executor's own clock (`start_ms`, `end_ms`), not wall time.
//! - **Sorting** orders the runs (newest, name, status with failures first, or slowest) and,
//!   apart from that, the selected run's steps (in plan order, or slowest first).
//! - **Artifacts** a failed step has: the capture file `plan_run` wrote beside the record
//!   (`step-<n>.capture.json`), and the run's recording when the answer names one (`recording`).
//!   Both are paths below the run's directory; the pane never reads them.
//! - **Export** writes a [`Plan`] as YAML that `Plan::parse` reads back to the same plan.

#![cfg_attr(not(test), allow(dead_code))]

use std::collections::HashMap;
use std::fmt::Write as _;

use serde_json::{Value, json};
use sim_plan::plan::Plan;

/// Where a run stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunStatus {
    Running,
    Passed,
    Failed,
    Canceled,
    Interrupted,
}

impl RunStatus {
    fn of(s: &str) -> Option<Self> {
        Some(match s {
            "running" => Self::Running,
            "passed" => Self::Passed,
            "failed" => Self::Failed,
            "canceled" => Self::Canceled,
            "interrupted" => Self::Interrupted,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
            Self::Interrupted => "interrupted",
        }
    }

    /// Sort rank: what needs a look first.
    fn rank(self) -> u8 {
        match self {
            Self::Failed => 0,
            Self::Interrupted => 1,
            Self::Running => 2,
            Self::Canceled => 3,
            Self::Passed => 4,
        }
    }
}

/// How a step ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepStatus {
    Passed,
    /// An optional step that failed; the run went on.
    Skipped,
    Failed,
    Interrupted,
}

impl StepStatus {
    fn of(s: &str) -> Option<Self> {
        Some(match s {
            "passed" => Self::Passed,
            "skipped" => Self::Skipped,
            "failed" => Self::Failed,
            "interrupted" => Self::Interrupted,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
        }
    }
}

/// What an artifact is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtifactKind {
    /// The failure capture (`screenshot` or `observe` answer) beside the record.
    Capture,
    Recording,
}

/// A file to open: `path` is relative to the run's directory (`<state>/broker/plans/<run>/`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Artifact {
    pub kind: ArtifactKind,
    pub path: String,
}

/// How the runs are ordered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RunSort {
    /// Latest start first.
    #[default]
    Newest,
    /// By plan name, then newest first.
    Name,
    /// Failed first, then interrupted, running, canceled, passed; newest first within a status.
    Status,
    /// Longest first.
    Duration,
}

/// How the selected run's steps are ordered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StepSort {
    #[default]
    Plan,
    /// Slowest first.
    Duration,
}

/// One run's row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The run id: the selection's key.
    pub run: String,
    pub plan: String,
    pub device: String,
    pub status: RunStatus,
    pub started_ms: u64,
    pub duration_ms: u64,
    pub steps: usize,
    pub passed: usize,
    /// The first failed step's index, for a failed run.
    pub failed_step: Option<usize>,
    pub selected: bool,
}

/// One step's row, with its timing columns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepRow {
    pub index: usize,
    pub tool: String,
    pub label: Option<String>,
    pub status: StepStatus,
    pub attempts: u32,
    /// Milliseconds after the run's first step started.
    pub offset_ms: u64,
    pub duration_ms: u64,
    pub error: Option<String>,
    pub artifacts: Vec<Artifact>,
}

#[derive(Clone, Debug)]
struct Run {
    id: String,
    plan: String,
    device: String,
    status: RunStatus,
    started_ms: u64,
    duration_ms: u64,
    error: Option<String>,
    recording: Option<String>,
    steps: Vec<StepRow>,
}

#[derive(Default)]
pub struct TestsPane {
    runs: Vec<Run>,
    plans: HashMap<String, Plan>,
    selected: Option<String>,
    sort: RunSort,
    step_sort: StepSort,
}

impl TestsPane {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add or replace a run from a `plan_status` answer; its id, or `None` when the answer has no
    /// `run` or a status the pane doesn't know. A step it can't read is dropped.
    pub fn push_status(&mut self, answer: &Value) -> Option<String> {
        let id = answer.get("run")?.as_str()?.to_owned();
        let status = RunStatus::of(answer.get("status")?.as_str()?)?;
        let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        let num = |v: &Value, k: &str| v.get(k).and_then(Value::as_u64);
        let raw: Vec<&Value> = answer.get("steps").and_then(Value::as_array).into_iter().flatten().collect();
        let zero = raw.iter().filter_map(|s| num(s, "start_ms")).min().unwrap_or(0);
        let steps = raw
            .iter()
            .filter_map(|s| {
                let index = usize::try_from(num(s, "index")?).ok()?;
                let start = num(s, "start_ms").unwrap_or(zero);
                let mut artifacts = Vec::new();
                if let Some(f) = text(s, "capture_file") {
                    artifacts.push(Artifact { kind: ArtifactKind::Capture, path: f });
                }
                Some(StepRow {
                    index,
                    tool: text(s, "tool")?,
                    label: text(s, "label"),
                    status: StepStatus::of(s.get("status")?.as_str()?)?,
                    attempts: num(s, "attempts").and_then(|n| u32::try_from(n).ok()).unwrap_or(1),
                    offset_ms: start.saturating_sub(zero),
                    duration_ms: num(s, "duration_ms").or_else(|| Some(num(s, "end_ms")?.saturating_sub(start))).unwrap_or(0),
                    error: text(s, "error"),
                    artifacts,
                })
            })
            .collect();
        let run = Run {
            id: id.clone(),
            plan: text(answer, "plan").unwrap_or_default(),
            device: text(answer, "device").unwrap_or_default(),
            status,
            started_ms: num(answer, "started_ms").unwrap_or(0),
            duration_ms: num(answer, "duration_ms").unwrap_or(0),
            error: text(answer, "error"),
            recording: text(answer, "recording"),
            steps,
        };
        match self.runs.iter_mut().find(|r| r.id == id) {
            Some(slot) => *slot = run,
            None => self.runs.push(run),
        }
        Some(id)
    }

    /// Keep `plan` as the source of `run`'s export.
    pub fn set_plan(&mut self, run: &str, plan: Plan) {
        self.plans.insert(run.to_owned(), plan);
    }

    /// The YAML of `run`'s plan, when the pane was given it.
    pub fn export(&self, run: &str) -> Option<String> {
        self.plans.get(run).map(plan_yaml)
    }

    /// The selected run's plan as YAML.
    pub fn export_selected(&self) -> Option<String> {
        self.export(self.selected.as_deref()?)
    }

    /// Forget every run and the selection.
    pub fn clear(&mut self) {
        self.runs.clear();
        self.plans.clear();
        self.selected = None;
    }

    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    /// What the pane says when there is nothing to list.
    pub fn empty_message(&self) -> Option<&'static str> {
        self.is_empty().then_some("No test runs yet. Plans run with plan_run appear here with their steps and timings.")
    }

    pub fn sort(&self) -> RunSort {
        self.sort
    }

    pub fn set_sort(&mut self, sort: RunSort) {
        self.sort = sort;
    }

    pub fn step_sort(&self) -> StepSort {
        self.step_sort
    }

    pub fn set_step_sort(&mut self, sort: StepSort) {
        self.step_sort = sort;
    }

    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// Select a run by id; an unknown id clears the selection.
    pub fn select(&mut self, run: Option<&str>) {
        self.selected = run.filter(|id| self.runs.iter().any(|r| r.id == *id)).map(str::to_owned);
    }

    /// The runs in the pane's sort order.
    pub fn rows(&self) -> Vec<Row> {
        let mut runs: Vec<&Run> = self.runs.iter().collect();
        // Newest first is the tie-break of every order; the run id makes it total.
        runs.sort_by(|a, b| {
            let primary = match self.sort {
                RunSort::Newest => std::cmp::Ordering::Equal,
                RunSort::Name => a.plan.cmp(&b.plan),
                RunSort::Status => a.status.rank().cmp(&b.status.rank()),
                RunSort::Duration => b.duration_ms.cmp(&a.duration_ms),
            };
            primary.then(b.started_ms.cmp(&a.started_ms)).then_with(|| a.id.cmp(&b.id))
        });
        runs.into_iter()
            .map(|r| Row {
                run: r.id.clone(),
                plan: r.plan.clone(),
                device: r.device.clone(),
                status: r.status,
                started_ms: r.started_ms,
                duration_ms: r.duration_ms,
                steps: r.steps.len(),
                passed: r.steps.iter().filter(|s| s.status == StepStatus::Passed).count(),
                failed_step: r.steps.iter().find(|s| s.status == StepStatus::Failed).map(|s| s.index),
                selected: self.selected.as_deref() == Some(r.id.as_str()),
            })
            .collect()
    }

    /// The selected run's steps in the step sort order; none without a selection.
    pub fn steps(&self) -> Vec<StepRow> {
        let Some(run) = self.selected_run() else { return Vec::new() };
        let mut steps = run.steps.clone();
        match self.step_sort {
            StepSort::Plan => steps.sort_by_key(|s| s.index),
            StepSort::Duration => steps.sort_by(|a, b| b.duration_ms.cmp(&a.duration_ms).then(a.index.cmp(&b.index))),
        }
        steps
    }

    /// Why the selected run ended `failed` or `interrupted`.
    pub fn error(&self) -> Option<&str> {
        self.selected_run()?.error.as_deref()
    }

    /// What to open for the selected run: the first failed step's capture, then the run's
    /// recording. Empty for a run that passed with no recording.
    pub fn artifacts(&self) -> Vec<Artifact> {
        let Some(run) = self.selected_run() else { return Vec::new() };
        let mut out: Vec<Artifact> =
            run.steps.iter().filter(|s| s.status == StepStatus::Failed).flat_map(|s| s.artifacts.iter().cloned()).collect();
        out.extend(run.recording.iter().map(|p| Artifact { kind: ArtifactKind::Recording, path: p.clone() }));
        out
    }

    /// The pane as text: the empty message, else one line a run (the selection `>`, status, plan,
    /// device, passed of steps, duration), then the selected run's steps with their timings.
    pub fn text(&self) -> String {
        if let Some(m) = self.empty_message() {
            return format!("{m}\n");
        }
        let mut out = String::new();
        for r in self.rows() {
            let _ = write!(
                out,
                "{} {} {} [{}] {}/{} steps {}",
                if r.selected { '>' } else { ' ' },
                r.status.name(),
                r.plan,
                r.device,
                r.passed,
                r.steps,
                ms(r.duration_ms)
            );
            if let Some(i) = r.failed_step {
                let _ = write!(out, " failed at step {i}");
            }
            out.push('\n');
        }
        for s in self.steps() {
            let _ = write!(
                out,
                "  {:>3} {:<11} {:<14} +{} {}",
                s.index,
                s.status.name(),
                s.label.as_deref().unwrap_or(&s.tool),
                ms(s.offset_ms),
                ms(s.duration_ms)
            );
            if s.attempts > 1 {
                let _ = write!(out, " ({} attempts)", s.attempts);
            }
            if let Some(e) = &s.error {
                let _ = write!(out, ": {e}");
            }
            out.push('\n');
        }
        for a in self.artifacts() {
            let _ = writeln!(out, "  open {}", a.path);
        }
        out
    }

    fn selected_run(&self) -> Option<&Run> {
        let id = self.selected.as_deref()?;
        self.runs.iter().find(|r| r.id == id)
    }
}

/// `1234` as `1.234s`, `80` as `80ms`.
fn ms(v: u64) -> String {
    if v < 1000 { format!("{v}ms") } else { format!("{}.{:03}s", v / 1000, v % 1000) }
}

/// `plan` as YAML that `Plan::parse` reads back to the same plan (positions aside). Strings are
/// written double-quoted (JSON's escapes are YAML's) and structured values as JSON flow, so no
/// text needs a block scalar's care.
pub fn plan_yaml(plan: &Plan) -> String {
    let q = |s: &str| json!(s).to_string();
    let mut out = String::new();
    let _ = writeln!(out, "name: {}", q(&plan.name));
    if let Some(d) = &plan.description {
        let _ = writeln!(out, "description: {}", q(d));
    }
    if let Some(p) = plan.platform {
        let _ = writeln!(out, "platform: {}", p.as_str());
    }
    if !plan.devices.is_empty() {
        out.push_str("devices:\n");
        for d in &plan.devices {
            match d.platform {
                None => {
                    let _ = writeln!(out, "  - {}", q(&d.label));
                }
                Some(p) => {
                    let _ = writeln!(out, "  - label: {}\n    platform: {}", q(&d.label), p.as_str());
                    if let Some(t) = &d.simulator_type {
                        let _ = writeln!(out, "    simulatorType: {}", q(t));
                    }
                    if let Some(v) = &d.ios_version {
                        let _ = writeln!(out, "    iosVersion: {}", q(v));
                    }
                }
            }
        }
    }
    if !plan.secret_parameters.is_empty() {
        let _ = writeln!(out, "secretParameters: {}", json!(plan.secret_parameters));
    }
    out.push_str("steps:\n");
    for s in &plan.steps {
        let _ = writeln!(out, "  - tool: {}", q(&s.tool));
        if let Some(l) = &s.label {
            let _ = writeln!(out, "    label: {}", q(l));
        }
        if s.optional {
            out.push_str("    optional: true\n");
        }
        if s.retries > 0 {
            let _ = writeln!(out, "    retries: {}", s.retries);
        }
        for (key, written) in &s.late {
            let _ = writeln!(out, "    {key}: {}", q(written));
        }
        if let Some(d) = &s.device {
            let _ = writeln!(out, "    device: {}", q(d));
        }
        if !s.params.is_empty() {
            let _ = writeln!(out, "    params: {}", Value::Object(s.params.clone()));
        }
        if let Some(e) = &s.expect {
            let mut m = serde_json::Map::new();
            if let Some(c) = &e.contains {
                m.insert("contains".into(), json!(c));
            }
            if let Some(c) = &e.not_contains {
                m.insert("notContains".into(), json!(c));
            }
            let _ = writeln!(out, "    expect: {}", Value::Object(m));
        }
        if !s.expectations.is_empty() {
            let _ = writeln!(out, "    expectations: {}", Value::Array(s.expectations.clone()));
        }
        if s.expect_fail {
            out.push_str("    expectation: fail\n");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::atomic::AtomicBool;

    use sim_plan::plan::PlanPlatform;
    use sim_plan::plan::run::{Capture, Clock, Outcome, PortError, Ports, RunOptions, RunRecord, StepPort, StepStatus as Exec, run};

    use super::*;

    /// A clock the fake port moves: every call takes `step` ms.
    #[derive(Clone, Default)]
    struct FakeClock(Rc<Cell<u64>>);

    impl Clock for FakeClock {
        fn now_ms(&mut self) -> u64 {
            self.0.get()
        }
        fn sleep_ms(&mut self, ms: u64) {
            self.0.set(self.0.get() + ms);
        }
    }

    /// Answers `{"ok": true}`; a call of a method in `fail` answers an error. Each call takes
    /// `step` ms; `cancel` is raised at the given call count.
    struct FakePort {
        clock: FakeClock,
        step: u64,
        fail: Vec<&'static str>,
        calls: Rc<RefCell<usize>>,
        cancel_at: Option<(usize, Rc<AtomicBool>)>,
    }

    impl StepPort for FakePort {
        fn call(&mut self, method: &str, _args: Value) -> Result<Value, PortError> {
            self.clock.0.set(self.clock.0.get() + self.step);
            *self.calls.borrow_mut() += 1;
            if let Some((at, flag)) = &self.cancel_at
                && *self.calls.borrow() == *at
            {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            if self.fail.contains(&method) { Err(PortError::Failed(format!("{method} failed"))) } else { Ok(json!({"ok": true})) }
        }
    }

    fn corpus(name: &str) -> Plan {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../crates/sim-plan/tests/plan_corpus");
        Plan::parse(&std::fs::read_to_string(dir.join(name)).unwrap()).unwrap()
    }

    /// Run `plan` on the fake port and answer what `plan_status` would (the shape of
    /// `sim-api`'s `render`).
    fn status_of(plan: &Plan, run_id: &str, started_ms: u64, step_ms: u64, fail: &[&'static str], cancel_at: Option<usize>) -> Value {
        let clock = FakeClock::default();
        let cancel = Rc::new(AtomicBool::new(false));
        let mut port = FakePort {
            clock: clock.clone(),
            step: step_ms,
            fail: fail.to_vec(),
            calls: Rc::default(),
            cancel_at: cancel_at.map(|n| (n, cancel.clone())),
        };
        let mapped = plan.map(plan.platform.or(Some(PlanPlatform::Android))).unwrap();
        let opts = RunOptions { screenshots_on_failure: true, capture: Capture::Screenshot, ..RunOptions::default() };
        let mut ports = Ports { default: &mut port, devices: BTreeMap::new() };
        let rec = run(&mapped, &opts, &mut ports, &mut clock.clone(), &cancel);
        render(plan, run_id, started_ms, &rec)
    }

    fn render(plan: &Plan, run_id: &str, started: u64, rec: &RunRecord) -> Value {
        let steps: Vec<Value> = rec
            .steps
            .iter()
            .map(|s| {
                let mut v = json!({
                    "index": s.index, "tool": s.tool, "attempts": s.attempts, "start_ms": s.start_ms, "end_ms": s.end_ms,
                    "duration_ms": s.end_ms - s.start_ms,
                    "status": match s.status { Exec::Passed => "passed", Exec::Skipped => "skipped", Exec::Failed => "failed", Exec::Interrupted => "interrupted" },
                });
                if let Some(e) = &s.error {
                    v["error"] = json!(e);
                }
                if s.capture.is_some() {
                    v["capture_file"] = json!(format!("step-{}.capture.json", s.index));
                }
                v
            })
            .collect();
        let status = match rec.outcome {
            Outcome::Passed => "passed",
            Outcome::Failed => "failed",
            Outcome::Canceled => "canceled",
            Outcome::Interrupted => "interrupted",
            Outcome::Skipped => "skipped",
        };
        let mut doc = json!({
            "run": run_id, "device": "emulator-5554", "plan": plan.name, "status": status, "started_ms": started,
            "duration_ms": rec.end_ms - rec.start_ms, "steps": steps,
        });
        if let Some(e) = &rec.error {
            doc["error"] = json!(e);
        }
        doc
    }

    /// A short plan whose second step is the one the tests fail.
    fn three_steps() -> Plan {
        Plan::parse("name: three\nsteps:\n  - tool: homeScreen\n  - tool: openLink\n    label: open page\n    url: https://example.com\n  - tool: homeScreen\n").unwrap()
    }

    fn pane() -> TestsPane {
        let plan = three_steps();
        let mut p = TestsPane::new();
        p.push_status(&status_of(&plan, "r-pass", 1_000, 10, &[], None));
        p.push_status(&status_of(&plan, "r-fail", 3_000, 25, &["open_url"], None));
        p.push_status(&status_of(&corpus("ios-corpus-bug-repro-reproduce-counter-bug.yaml"), "r-cancel", 2_000, 5, &[], Some(3)));
        p
    }

    #[test]
    fn a_passed_run_lists_every_step_with_its_timings() {
        let mut p = pane();
        p.select(Some("r-pass"));
        let row = p.rows().into_iter().find(|r| r.run == "r-pass").unwrap();
        assert_eq!((row.status, row.steps, row.passed, row.failed_step), (RunStatus::Passed, 3, 3, None));
        assert!(row.selected);
        let steps = p.steps();
        assert_eq!(steps.iter().map(|s| s.status).collect::<Vec<_>>(), [super::StepStatus::Passed; 3]);
        // Each step makes one call of 10 ms: the offsets run 0, 10, 20 and each lasts 10.
        assert_eq!(steps.iter().map(|s| s.offset_ms).collect::<Vec<_>>(), [0, 10, 20]);
        assert_eq!(steps.iter().map(|s| s.duration_ms).collect::<Vec<_>>(), [10, 10, 10]);
        assert!(p.artifacts().is_empty() && p.error().is_none());
    }

    #[test]
    fn a_failed_run_names_the_failed_step_and_its_artifacts() {
        let mut p = pane();
        p.select(Some("r-fail"));
        let row = p.rows().into_iter().find(|r| r.run == "r-fail").unwrap();
        assert_eq!((row.status, row.steps, row.passed, row.failed_step), (RunStatus::Failed, 2, 1, Some(1)));
        let failed = &p.steps()[1];
        assert_eq!((failed.status, failed.error.as_deref()), (super::StepStatus::Failed, Some("open_url failed")));
        assert_eq!(p.artifacts(), [Artifact { kind: ArtifactKind::Capture, path: "step-1.capture.json".into() }]);
        assert!(p.error().is_some());
        let text = p.text();
        assert!(text.contains("failed three [emulator-5554] 1/2 steps") && text.contains("failed at step 1"), "{text}");
        assert!(text.contains("open step-1.capture.json"), "{text}");
    }

    #[test]
    fn a_recording_is_linked_after_the_failure_capture() {
        let mut p = pane();
        let mut answer = status_of(&three_steps(), "r-rec", 4_000, 10, &["open_url"], None);
        answer["recording"] = json!("recording.mp4");
        p.push_status(&answer);
        p.select(Some("r-rec"));
        let kinds: Vec<_> = p.artifacts().iter().map(|a| a.kind).collect();
        assert_eq!(kinds, [ArtifactKind::Capture, ArtifactKind::Recording]);
        assert_eq!(p.artifacts()[1].path, "recording.mp4");
    }

    #[test]
    fn a_canceled_run_keeps_the_steps_it_finished() {
        let mut p = pane();
        p.select(Some("r-cancel"));
        let row = p.rows().into_iter().find(|r| r.run == "r-cancel").unwrap();
        assert_eq!(row.status, RunStatus::Canceled);
        assert!(row.steps >= 1 && row.steps < corpus("ios-corpus-bug-repro-reproduce-counter-bug.yaml").steps.len(), "{row:?}");
        assert_eq!(row.failed_step, None);
        assert!(p.text().contains("canceled "), "{}", p.text());
    }

    #[test]
    fn retries_show_as_attempts_and_the_step_duration_covers_them() {
        let mut answer = status_of(&three_steps(), "r", 0, 10, &[], None);
        answer["steps"][0]["attempts"] = json!(3);
        let mut p = TestsPane::new();
        p.push_status(&answer);
        p.select(Some("r"));
        assert_eq!(p.steps()[0].attempts, 3);
        assert!(p.text().contains("(3 attempts)"), "{}", p.text());
    }

    #[test]
    fn runs_sort_by_newest_name_status_and_duration() {
        let mut p = pane();
        let order = |p: &TestsPane| p.rows().into_iter().map(|r| r.run).collect::<Vec<_>>();
        assert_eq!(order(&p), ["r-fail", "r-cancel", "r-pass"], "newest first by default");
        assert_eq!((p.sort(), p.step_sort()), (RunSort::Newest, StepSort::Plan));
        p.set_sort(RunSort::Name);
        assert_eq!(order(&p), ["r-cancel", "r-fail", "r-pass"], "the corpus plan sorts before three");
        p.set_sort(RunSort::Status);
        assert_eq!(order(&p), ["r-fail", "r-cancel", "r-pass"], "failed, canceled, passed");
        p.set_sort(RunSort::Duration);
        let durations: Vec<u64> = p.rows().iter().map(|r| r.duration_ms).collect();
        assert!(durations.windows(2).all(|w| w[0] >= w[1]), "{durations:?}");
    }

    #[test]
    fn steps_sort_slowest_first_with_plan_order_on_ties() {
        let mut answer = status_of(&three_steps(), "r", 0, 10, &[], None);
        answer["steps"][2]["duration_ms"] = json!(90);
        let mut p = TestsPane::new();
        p.push_status(&answer);
        p.select(Some("r"));
        p.set_step_sort(StepSort::Duration);
        assert_eq!(p.steps().iter().map(|s| s.index).collect::<Vec<_>>(), [2, 0, 1]);
        p.set_step_sort(StepSort::Plan);
        assert_eq!(p.steps().iter().map(|s| s.index).collect::<Vec<_>>(), [0, 1, 2]);
    }

    #[test]
    fn polling_a_run_updates_its_row_and_keeps_the_selection() {
        let mut p = TestsPane::new();
        p.push_status(&json!({"run": "r", "plan": "three", "status": "running", "started_ms": 5}));
        p.select(Some("r"));
        assert_eq!(p.rows()[0].status, RunStatus::Running);
        p.push_status(&status_of(&three_steps(), "r", 5, 10, &[], None));
        assert_eq!((p.rows().len(), p.selected(), p.rows()[0].status), (1, Some("r"), RunStatus::Passed));
        p.select(Some("nope"));
        assert_eq!(p.selected(), None);
    }

    #[test]
    fn answers_it_cannot_read_add_nothing() {
        let mut p = TestsPane::new();
        assert_eq!(p.push_status(&json!({"plan": "x", "status": "passed"})), None);
        assert_eq!(p.push_status(&json!({"run": "r", "status": "exploded"})), None);
        assert!(p.is_empty());
        assert!(p.text().starts_with("No test runs yet."), "{}", p.text());
        p.push_status(&json!({"run": "r", "status": "passed", "steps": [{"tool": "x"}, "junk"]}));
        p.select(Some("r"));
        assert!(p.steps().is_empty());
        p.clear();
        assert!(p.is_empty() && p.selected().is_none());
    }

    /// A plan with every key `Plan` keeps, zeroed positions, for comparing a re-parse.
    fn unplaced(mut p: Plan) -> Plan {
        fn zero(steps: &mut [sim_plan::plan::Step]) {
            for s in steps {
                s.at = Default::default();
                zero(&mut s.nested);
            }
        }
        zero(&mut p.steps);
        p
    }

    #[test]
    fn export_reparses_to_the_same_plan() {
        let plan = Plan::parse(concat!(
            "name: \"Odd: name # here\"\ndescription: two\\nlines\nplatform: ios\nsecretParameters: [PIN]\n",
            "devices:\n  - label: a\n    platform: ios\n    simulatorType: iPhone 17\n    iosVersion: '27.0'\n  - label: b\n    platform: android\n",
            "steps:\n  - tool: homeScreen\n    device: a\n    optional: true\n    retries: 2\n    label: go home\n",
            "  - tool: inputText\n    text: '${PIN}'\n    expect:\n      contains: ok\n      notContains: \"bad: \\\"x\\\"\"\n",
            "    expectations:\n      - {text: Done}\n",
        ))
        .unwrap();
        let mut p = TestsPane::new();
        p.push_status(&json!({"run": "r", "status": "passed"}));
        p.set_plan("r", plan.clone());
        assert!(p.export("r").is_some());
        p.select(Some("r"));
        let yaml = p.export_selected().unwrap();
        let back = Plan::parse(&yaml).unwrap_or_else(|e| panic!("{e}\n{yaml}"));
        assert_eq!(unplaced(back), unplaced(plan), "{yaml}");
        assert_eq!(p.export("other"), None);
    }

    #[test]
    fn export_writes_a_critical_sections_lock_count_and_nested_steps() {
        let plan = Plan::parse(concat!(
            "name: t\ndevices: [A, B]\nsteps:\n",
            "  - tool: criticalSection\n    device: A\n    params:\n      lock: L\n      deviceCount: 2\n      timeout: 500\n",
            "      steps:\n        - tool: openLink\n          device: A\n          url: x\n",
        ))
        .unwrap();
        let yaml = plan_yaml(&plan);
        let back = Plan::parse(&yaml).unwrap_or_else(|e| panic!("{e}\n{yaml}"));
        let s = &back.steps[0];
        assert_eq!((s.tool.as_str(), s.params["lock"].as_str(), s.params["deviceCount"].as_u64()), ("criticalSection", Some("L"), Some(2)));
        assert_eq!((s.nested.len(), s.nested[0].tool.as_str(), s.nested[0].device.as_deref()), (1, "openLink", Some("A")));
        assert_eq!(unplaced(back), unplaced(plan), "{yaml}");
    }

    #[test]
    fn every_corpus_plan_exports_and_reparses() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../crates/sim-plan/tests/plan_corpus");
        let mut n = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|e| e != "yaml") {
                continue;
            }
            let plan = Plan::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let yaml = plan_yaml(&plan);
            let back = Plan::parse(&yaml).unwrap_or_else(|e| panic!("{}: {e}\n{yaml}", path.display()));
            assert_eq!(unplaced(back), unplaced(plan), "{}", path.display());
            n += 1;
        }
        assert!(n >= 20, "{n} corpus plans");
    }
}
