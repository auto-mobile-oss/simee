//! AutoMobile's plan format (#2467): the YAML a plan author writes, parsed and validated without a
//! device, and each step mapped to the simee method calls that run it.
//!
//! A plan is `name`, `steps` and a few optional fields (the schema is AutoMobile's
//! `test-plan.schema.json`). A step is a `tool` with its parameters either under `params` or as
//! top-level keys; `params` wins where both name a key, as AutoMobile's normalizer does.
//!
//! Syntax errors, unknown top-level keys and wrongly typed fields carry the position
//! serde-saphyr reports; a semantic error (a blank device label, a step on a device the plan never
//! declares) carries the position of the YAML node it is about, the way `diff::spec` and
//! `gym::task` do. [`Plan::map`] then turns each step into [`map::Call`]s, or fails with
//! [`ErrorKind::Unsupported`] naming the tool (or the option of a tool) simee has no method for.
//!
//! Nothing here touches a device or the disk. `${name}` placeholders stay in the values: the
//! runner substitutes parameters before it sends a call.

use std::collections::BTreeMap;
use std::fmt;

use serde::Deserialize;
use serde_json::{Map, Value};
use serde_saphyr::Spanned;
use sim_core::broker::requirement::Requirement;

pub mod cond;
pub mod include;
pub mod map;
pub mod run;
mod typed;

pub use cond::{DeviceFacts, Guard, When};
pub use include::{FsLoader, Loader, MAX_INCLUDE_DEPTH};
pub use map::{Call, MappedStep, Resolve, Section, Shown, Space, Target};

/// The most steps and devices a plan may have. A plan is data from outside; these keep one file
/// from making validation or mapping allocate without bound.
pub const MAX_STEPS: usize = 10_000;
pub const MAX_DEVICES: usize = 64;
/// The most extra attempts one step may ask for.
pub const MAX_RETRIES: u32 = 20;

/// What went wrong with a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorKind {
    /// The plan is not valid: syntax, a wrong type, a missing field, a bad value.
    Invalid,
    /// The plan is valid, but simee has no method for this step. `tool` names the AutoMobile tool.
    Unsupported { tool: String },
}

/// A parse, validation or mapping failure, with the 1-based position it is about (0 when unknown).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanError {
    pub line: u32,
    pub column: u32,
    pub kind: ErrorKind,
    pub message: String,
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 { f.write_str(&self.message) } else { write!(f, "{}:{}: {}", self.line, self.column, self.message) }
    }
}

impl std::error::Error for PlanError {}

/// Where a step or field sits in the plan's text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pos {
    pub line: u32,
    pub column: u32,
}

impl Pos {
    fn of<T>(s: &Spanned<T>) -> Pos {
        Pos { line: s.referenced.line() as u32, column: s.referenced.column() as u32 }
    }
}

pub(crate) fn invalid(at: Pos, message: impl Into<String>) -> PlanError {
    PlanError { line: at.line, column: at.column, kind: ErrorKind::Invalid, message: message.into() }
}

pub(crate) fn unsupported(at: Pos, tool: &str, message: impl Into<String>) -> PlanError {
    PlanError { line: at.line, column: at.column, kind: ErrorKind::Unsupported { tool: tool.to_string() }, message: message.into() }
}

/// The platform a plan names. AutoMobile's five, as the schema lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlanPlatform {
    Android,
    Ios,
    Tvos,
    Visionos,
    Watchos,
}

impl PlanPlatform {
    pub fn as_str(self) -> &'static str {
        match self {
            PlanPlatform::Android => "android",
            PlanPlatform::Ios => "ios",
            PlanPlatform::Tvos => "tvos",
            PlanPlatform::Visionos => "visionos",
            PlanPlatform::Watchos => "watchos",
        }
    }
}

/// A device a multi-device plan declares: a label, or a label with the platform and simulator it
/// wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanDevice {
    pub label: String,
    pub platform: Option<PlanPlatform>,
    pub simulator_type: Option<String>,
    pub ios_version: Option<String>,
}

/// One step as written: the tool, its merged parameters and the keys every step may carry.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    /// Where the step starts in the text.
    pub at: Pos,
    pub tool: String,
    pub label: Option<String>,
    /// A best-effort step: when it fails the run records it as skipped and goes on.
    pub optional: bool,
    /// Extra attempts after a failure (`retries: 2` runs a failing step three times).
    pub retries: u32,
    /// `optional` and `retries` as written, when they are a `${name}` that has no value yet.
    pub late: BTreeMap<&'static str, String>,
    /// The device label the step runs on (`params.device` wins over a top-level `device`).
    pub device: Option<String>,
    /// The tool's parameters: the step's top-level keys under `params`' (which win).
    pub params: Map<String, Value>,
    /// `expect.contains` / `expect.notContains`, literal checks on the step's output.
    pub expect: Option<Expect>,
    /// `expectations`: assertions on the screen after the step, kept as written for the runner.
    pub expectations: Vec<Value>,
    /// `expectation: fail`: the step is expected to fail, so the runner inverts its outcome.
    pub expect_fail: bool,
    /// A `criticalSection`'s nested `params.steps`, parsed like the top level (empty for any
    /// other tool).
    pub nested: Vec<Step>,
    /// Why `nested` is not a valid section body. Reading a plan stays lenient about a section's
    /// parameters (`coordination::check` words those errors as AutoMobile does); mapping reports it.
    pub nested_error: Option<PlanError>,
    /// `include: path`: the plan file this step stands for, relative to the including plan. Only
    /// [`Plan::expand_includes`] makes steps of it; `params` are its parameters.
    pub include: Option<String>,
    /// What must hold for the step to run: the `when:` of the step and of every group around it,
    /// and `requires:` of the plans it was included from. A false guard skips the step.
    pub guards: Vec<Guard>,
    /// The included plan file the step came from (root-relative); `None` for the plan itself.
    pub source: Option<String>,
}

/// A step's literal output checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expect {
    pub contains: Option<String>,
    pub not_contains: Option<String>,
}

/// A parsed, validated plan.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub name: String,
    pub description: Option<String>,
    pub platform: Option<PlanPlatform>,
    pub devices: Vec<PlanDevice>,
    /// Parameter names whose values are sensitive.
    pub secret_parameters: Vec<String>,
    /// `requires:`: the device the plan needs, as `session_open` says it. A run on a device that
    /// doesn't satisfy it is skipped, not failed.
    pub requires: Option<Requirement>,
    pub steps: Vec<Step>,
}

type Node = Spanned<BTreeMap<String, Value>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Raw {
    name: Spanned<String>,
    description: Option<String>,
    platform: Option<Spanned<PlanPlatform>>,
    devices: Option<Spanned<Vec<Spanned<Value>>>>,
    steps: Spanned<Vec<Node>>,
    requires: Option<Spanned<Value>>,
    mcp_version: Option<Spanned<String>>,
    // Legacy and informational fields: accepted, not used.
    #[allow(dead_code)]
    generated: Option<String>,
    #[allow(dead_code)]
    app_id: Option<String>,
    #[allow(dead_code)]
    parameters: Option<Value>,
    #[serde(default)]
    secret_parameters: Vec<String>,
    #[allow(dead_code)]
    metadata: Option<Value>,
}

/// A second reading of the plan for the positions of a `criticalSection`'s nested steps: the list
/// under `params.steps`, else beside `tool`. Anything else in a step is ignored here.
#[derive(Deserialize)]
struct Probe {
    steps: Vec<ProbeStep>,
}

#[derive(Deserialize)]
struct ProbeStep {
    params: Option<ProbeParams>,
    steps: Option<Vec<Node>>,
}

#[derive(Deserialize)]
struct ProbeParams {
    steps: Option<Vec<Node>>,
}

fn unmark_nodes(nodes: &mut [Node]) {
    for n in nodes {
        n.value = std::mem::take(&mut n.value)
            .into_iter()
            .map(|(mut k, mut v)| {
                typed::unmark(&mut k);
                typed::unmark_value(&mut v);
                (k, v)
            })
            .collect();
    }
}

impl ProbeStep {
    fn unmark(&mut self) {
        let params = self.params.as_mut().and_then(|p| p.steps.as_mut());
        params.into_iter().chain(&mut self.steps).for_each(|s| unmark_nodes(s));
    }

    fn into_nested(self) -> Vec<Node> {
        self.params.and_then(|p| p.steps).or(self.steps).unwrap_or_default()
    }
}

/// The keys every step may carry; the rest are the tool's own parameters.
const STEP_KEYS: &[&str] = &[
    "tool",
    "command",
    "params",
    "device",
    "label",
    "optional",
    "retries",
    "description",
    "expect",
    "expectations",
    "expectation",
    "geometry",
    "when",
    "include",
];

impl Plan {
    /// Parse and validate a plan file.
    pub fn parse(yaml: &str) -> Result<Plan, PlanError> {
        // A bare `${name}` inside `{...}` or `[...]` is no YAML: read the plan with its braces out of
        // the way (#5124). A plan that can't be read that way either is wrong elsewhere, and that reading says where.
        let read = match read_yaml::<Raw>(yaml) {
            Err(first) => match typed::mark(yaml) {
                Some(marked) => match read_yaml::<Raw>(&marked) {
                    Ok(mut raw) => {
                        raw.unmark();
                        let mut nested = read_yaml::<Probe>(&marked).map(|p| p.steps).unwrap_or_default();
                        nested.iter_mut().for_each(ProbeStep::unmark);
                        return raw.finish(nested);
                    }
                    Err(e) => Err(e),
                },
                None => Err(first),
            },
            read => read,
        };
        let raw = read.map_err(|e| {
            let (line, column) = e.location().map_or((0, 0), |l| (l.line() as u32, l.column() as u32));
            let mut message = strip_position(&e.to_string());
            typed::unmark(&mut message);
            invalid(Pos { line, column }, message)
        })?;
        // A step's own parameters are values without positions; the nested steps of a
        // `criticalSection` are read a second time, with theirs.
        let nested = read_yaml::<Probe>(yaml).map(|p| p.steps).unwrap_or_default();
        raw.finish(nested)
    }

    /// Map every step to simee method calls, or fail at the first step that has none. `platform`
    /// is the platform of the device the runner drives: the fallback when the step, its device
    /// and the plan name none.
    pub fn map(&self, platform: Option<PlanPlatform>) -> Result<Vec<MappedStep>, PlanError> {
        self.map_for(Target { platform, ..Target::default() })
    }

    /// [`Plan::map`] for a described target device.
    pub fn map_for(&self, target: Target) -> Result<Vec<MappedStep>, PlanError> {
        self.steps.iter().enumerate().map(|(i, s)| map::map_step(self, target, i, s)).collect()
    }
}

/// YAML 1.2, as AutoMobile reads it: only `true` and `false` are booleans, so `text: No` and `text: On`
/// are the words on the screen.
fn read_yaml<T: serde::de::DeserializeOwned>(yaml: &str) -> Result<T, serde_saphyr::Error> {
    serde_saphyr::from_str_with_options(yaml, serde_saphyr::options! { strict_booleans: true })
}

/// An error's text without the parser's own "at line N column M" tail (the position is a field).
fn strip_position(s: &str) -> String {
    let first = s.lines().next().unwrap_or(s);
    match first.find(" at line ") {
        Some(i) => first[..i].to_string(),
        None => first.to_string(),
    }
}

impl Raw {
    /// Put the placeholders of a plan read from [`typed::mark`]'s text back.
    fn unmark(&mut self) {
        typed::unmark(&mut self.name.value);
        self.description.iter_mut().for_each(typed::unmark);
        self.secret_parameters.iter_mut().for_each(typed::unmark);
        self.requires.iter_mut().for_each(|r| typed::unmark_value(&mut r.value));
        self.devices.iter_mut().flat_map(|d| &mut d.value).for_each(|d| typed::unmark_value(&mut d.value));
        unmark_nodes(&mut self.steps.value);
    }

    fn finish(self, nested: Vec<ProbeStep>) -> Result<Plan, PlanError> {
        let at = Pos::of(&self.name);
        if self.name.value.trim().is_empty() {
            return Err(invalid(at, "`name` is empty"));
        }
        if let Some(v) = &self.mcp_version
            && !is_semver(&v.value)
        {
            return Err(invalid(Pos::of(v), format!("`mcpVersion` is `{}`: expected `major.minor.patch`", v.value)));
        }
        let mut seen_secret = Vec::new();
        for s in &self.secret_parameters {
            if s.is_empty() {
                return Err(invalid(at, "`secretParameters` has an empty name"));
            }
            if seen_secret.contains(&s) {
                return Err(invalid(at, format!("`secretParameters` names `{s}` twice")));
            }
            seen_secret.push(s);
        }
        let devices = match &self.devices {
            Some(d) => parse_devices(d)?,
            None => Vec::new(),
        };
        if self.steps.value.is_empty() {
            return Err(invalid(Pos::of(&self.steps), "`steps` is empty: a plan has at least one step"));
        }
        if self.steps.value.len() > MAX_STEPS {
            return Err(invalid(Pos::of(&self.steps), format!("a plan has at most {MAX_STEPS} steps")));
        }
        let mut nested = nested.into_iter().map(ProbeStep::into_nested).collect::<Vec<_>>();
        nested.resize_with(self.steps.value.len(), Vec::new);
        let requires = self.requires.as_ref().map(|r| cond::parse_requirement(Pos::of(r), &r.value)).transpose()?;
        let mut steps = Vec::new();
        for (n, sub) in self.steps.value.iter().zip(&nested) {
            parse_entry(Pos::of(n), &n.value, sub, &devices, &[], 0, &mut steps)?;
            if steps.len() > MAX_STEPS {
                return Err(invalid(Pos::of(&self.steps), format!("a plan has at most {MAX_STEPS} steps")));
            }
        }
        Ok(Plan {
            name: self.name.value,
            description: self.description,
            platform: self.platform.map(|p| p.value),
            devices,
            secret_parameters: self.secret_parameters,
            requires,
            steps,
        })
    }
}

fn is_semver(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

fn parse_devices(list: &Spanned<Vec<Spanned<Value>>>) -> Result<Vec<PlanDevice>, PlanError> {
    if list.value.is_empty() {
        return Err(invalid(Pos::of(list), "`devices` is empty: name at least one device or drop the key"));
    }
    if list.value.len() > MAX_DEVICES {
        return Err(invalid(Pos::of(list), format!("a plan has at most {MAX_DEVICES} devices")));
    }
    let mut out: Vec<PlanDevice> = Vec::new();
    for item in &list.value {
        let at = Pos::of(item);
        let d = match &item.value {
            Value::String(label) => PlanDevice { label: label.clone(), platform: None, simulator_type: None, ios_version: None },
            Value::Object(o) => {
                if let Some(k) = o.keys().find(|k| !["label", "platform", "simulatorType", "iosVersion"].contains(&k.as_str())) {
                    return Err(invalid(at, format!("a device has no `{k}` key (label, platform, simulatorType, iosVersion)")));
                }
                let label = o
                    .get("label")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid(at, "a device object needs a string `label`"))?
                    .to_string();
                let platform = match o.get("platform") {
                    Some(p) => Some(
                        serde_json::from_value::<PlanPlatform>(p.clone())
                            .map_err(|_| invalid(at, format!("device `{label}`: `platform` is android, ios, tvos, visionos or watchos")))?,
                    ),
                    None => return Err(invalid(at, format!("device `{label}` needs a `platform`"))),
                };
                let text = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_string);
                PlanDevice { label, platform, simulator_type: text("simulatorType"), ios_version: text("iosVersion") }
            }
            _ => return Err(invalid(at, "a device is a label or an object with `label` and `platform`")),
        };
        if d.label.trim().is_empty() {
            return Err(invalid(at, "a device label has a non-blank character"));
        }
        if out.iter().any(|o| o.label == d.label) {
            return Err(invalid(at, format!("device `{}` is listed twice", d.label)));
        }
        out.push(d);
    }
    Ok(out)
}

/// The deepest a `when` group may nest in another.
const MAX_GROUP_DEPTH: usize = 8;

/// One entry of a `steps` list: a step, or a group (`when:` and `steps:` with no tool) whose steps
/// each take the group's condition. `guards` are those of the groups around it.
fn parse_entry(
    at: Pos,
    m: &BTreeMap<String, Value>,
    nested_nodes: &[Node],
    devices: &[PlanDevice],
    guards: &[Guard],
    depth: usize,
    out: &mut Vec<Step>,
) -> Result<(), PlanError> {
    let own = match m.get("when") {
        None | Some(Value::Null) => None,
        Some(w) => Some(Guard::When(When::parse(at, w)?)),
    };
    let is_group = own.is_some() && !["tool", "command", "include"].iter().any(|k| m.contains_key(*k)) && m.contains_key("steps");
    let mut guards = guards.to_vec();
    guards.extend(own);
    if !is_group {
        let mut step = parse_step(at, m, nested_nodes, devices)?;
        step.guards = guards;
        out.push(step);
        return Ok(());
    }
    if depth >= MAX_GROUP_DEPTH {
        return Err(invalid(at, format!("`when` groups nest at most {MAX_GROUP_DEPTH} deep")));
    }
    if let Some(k) = m.keys().find(|k| *k != "when" && *k != "steps" && *k != "label" && *k != "description") {
        return Err(invalid(at, format!("a `when` group has `when`, `steps` and `label`, not `{k}`")));
    }
    let Some(Value::Array(items)) = m.get("steps") else { return Err(invalid(at, "a `when` group's `steps` is a list")) };
    if items.is_empty() {
        return Err(invalid(at, "a `when` group's `steps` is empty: it has at least one step"));
    }
    for (i, item) in items.iter().enumerate() {
        let Value::Object(o) = item else { return Err(invalid(at, format!("`when` group steps[{}] is a mapping", i + 1))) };
        let child: BTreeMap<String, Value> = o.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        if matches!(child.get("tool").or_else(|| child.get("command")), Some(Value::String(t)) if t == "criticalSection") {
            return Err(invalid(at, "a `criticalSection` is not supported inside a `when` group: give the section step its own `when`"));
        }
        parse_entry(at, &child, &[], devices, &guards, depth + 1, out)
            .map_err(|e| PlanError { message: format!("`when` group steps[{}]: {}", i + 1, e.message), ..e })?;
    }
    Ok(())
}

fn parse_step(at: Pos, m: &BTreeMap<String, Value>, nested_nodes: &[Node], devices: &[PlanDevice]) -> Result<Step, PlanError> {
    // `command` is AutoMobile's older name for `tool`; an `include` step has neither.
    let include = match m.get("include") {
        None | Some(Value::Null) => None,
        Some(Value::String(p)) if !p.trim().is_empty() => Some(p.clone()),
        Some(_) => return Err(invalid(at, "`include` is the relative path of a plan file")),
    };
    let tool = match (m.get("tool").or_else(|| m.get("command")), &include) {
        (Some(_), Some(_)) => return Err(invalid(at, "a step has a `tool` or an `include`, not both")),
        (None, Some(_)) => "include".to_string(),
        (Some(Value::String(t)), None) if !t.is_empty() => t.clone(),
        (Some(_), None) => return Err(invalid(at, "`tool` is a non-empty string")),
        (None, None) => return Err(invalid(at, "a step needs a `tool` (or an `include`)")),
    };
    let text = |k: &str| -> Result<Option<String>, PlanError> {
        match m.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(invalid(at, format!("step `{tool}`: `{k}` is a string"))),
        }
    };
    let label = text("label")?.or(text("description")?);
    // One that is only a placeholder is filled in with the run's parameters (`Plan::fill_typed`).
    let mut late = BTreeMap::new();
    let mut is_late = |k: &'static str| match m.get(k) {
        Some(Value::String(s)) if typed::is_placeholder(s) => late.insert(k, s.clone()).is_none(),
        _ => false,
    };
    let optional = match m.get("optional") {
        _ if is_late("optional") => false,
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(invalid(at, format!("step `{tool}`: `optional` is true or false"))),
    };
    let retries = match m.get("retries") {
        _ if is_late("retries") => 0,
        None | Some(Value::Null) => 0,
        Some(Value::Number(n)) => n
            .as_u64()
            .filter(|n| *n <= u64::from(MAX_RETRIES))
            .ok_or_else(|| invalid(at, format!("step `{tool}`: `retries` is a whole number from 0 to {MAX_RETRIES}")))?
            as u32,
        Some(_) => return Err(invalid(at, format!("step `{tool}`: `retries` is a whole number from 0 to {MAX_RETRIES}"))),
    };
    // Top-level keys first, `params` over them.
    let mut params = Map::new();
    for (k, v) in m {
        if !STEP_KEYS.contains(&k.as_str()) {
            params.insert(k.clone(), v.clone());
        }
    }
    match m.get("params") {
        None | Some(Value::Null) => {}
        Some(Value::Object(p)) => params.extend(p.iter().map(|(k, v)| (k.clone(), v.clone()))),
        Some(_) => return Err(invalid(at, format!("step `{tool}`: `params` is a mapping"))),
    }
    // `params.device` overrides the inline one.
    let device = match params.get("device").or_else(|| m.get("device")) {
        None | Some(Value::Null) => None,
        Some(Value::String(d)) if !d.trim().is_empty() => Some(d.clone()),
        Some(_) => return Err(invalid(at, format!("step `{tool}`: `device` is a non-blank label"))),
    };
    if let Some(d) = &device {
        if devices.is_empty() {
            return Err(invalid(at, format!("step `{tool}` names device `{d}`, but the plan declares no `devices`")));
        }
        if !devices.iter().any(|x| &x.label == d) {
            let known: Vec<&str> = devices.iter().map(|x| x.label.as_str()).collect();
            return Err(invalid(
                at,
                format!("step `{tool}` names device `{d}`, which the plan does not declare (devices: {})", known.join(", ")),
            ));
        }
    }
    let expect = match m.get("expect") {
        None | Some(Value::Null) => None,
        Some(Value::Object(o)) => {
            if let Some(k) = o.keys().find(|k| *k != "contains" && *k != "notContains") {
                return Err(invalid(at, format!("step `{tool}`: `expect` has no `{k}` key (contains, notContains)")));
            }
            let get = |k: &str| -> Result<Option<String>, PlanError> {
                match o.get(k) {
                    None => Ok(None),
                    Some(Value::String(s)) if !s.is_empty() => Ok(Some(s.clone())),
                    Some(_) => Err(invalid(at, format!("step `{tool}`: `expect.{k}` is a non-empty string"))),
                }
            };
            let e = Expect { contains: get("contains")?, not_contains: get("notContains")? };
            if e.contains.is_none() && e.not_contains.is_none() {
                return Err(invalid(at, format!("step `{tool}`: `expect` has `contains` or `notContains`")));
            }
            Some(e)
        }
        Some(_) => return Err(invalid(at, format!("step `{tool}`: `expect` is a mapping"))),
    };
    let expectations = match m.get("expectations") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a.clone(),
        Some(_) => return Err(invalid(at, format!("step `{tool}`: `expectations` is a list"))),
    };
    let expect_fail = match m.get("expectation") {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) if s == "fail" => true,
        Some(Value::String(s)) if s == "pass" => false,
        Some(_) => return Err(invalid(at, format!("step `{tool}`: `expectation` is `fail` or `pass`"))),
    };
    let (nested, nested_error) = if tool == "criticalSection" {
        match parse_section_steps(at, device.as_deref(), params.get("steps"), nested_nodes, devices) {
            Ok(steps) => (steps, None),
            Err(e) => (Vec::new(), Some(e)),
        }
    } else {
        (Vec::new(), None)
    };
    Ok(Step {
        at,
        tool,
        label,
        optional,
        retries,
        late,
        device,
        params,
        expect,
        expectations,
        expect_fail,
        nested,
        nested_error,
        include,
        guards: Vec::new(),
        source: None,
    })
}

/// A `criticalSection`'s `steps`: a non-empty list, each step parsed like a top-level one. AutoMobile
/// (`criticalSectionTools.ts`, commit `c3d9a7e29f`) refuses a nested `criticalSection` or `barrier`
/// (the holder would wait for peers that cannot enter until it lets go) and a step on another
/// device, and asks for the device on every nested step.
fn parse_section_steps(
    at: Pos,
    owner: Option<&str>,
    raw: Option<&Value>,
    nodes: &[Node],
    devices: &[PlanDevice],
) -> Result<Vec<Step>, PlanError> {
    let Some(owner) = owner else {
        return Err(invalid(at, "step `criticalSection`: needs a `device`: a section runs on one device"));
    };
    match raw {
        Some(Value::Array(a)) if !a.is_empty() => {}
        Some(Value::Array(_)) => return Err(invalid(at, "step `criticalSection`: `steps` is empty: a section has at least one step")),
        Some(Value::Null) | None => return Err(invalid(at, "step `criticalSection`: needs `steps`")),
        Some(_) => return Err(invalid(at, "step `criticalSection`: `steps` is a list")),
    }
    if nodes.len() != raw.and_then(Value::as_array).map_or(0, Vec::len) {
        return Err(invalid(at, "step `criticalSection`: `steps` is a list of mappings, each with a `tool`"));
    }
    if nodes.len() > MAX_STEPS {
        return Err(invalid(at, format!("a section has at most {MAX_STEPS} steps")));
    }
    let mut out = Vec::with_capacity(nodes.len());
    for (i, node) in nodes.iter().enumerate() {
        let n = i + 1;
        let tool = node.value.get("tool").or_else(|| node.value.get("command")).and_then(Value::as_str).unwrap_or_default();
        if tool == "criticalSection" || tool == "barrier" {
            return Err(invalid(
                Pos::of(node),
                format!(
                    "steps[{n}] (`{tool}`): nested critical sections are not supported: a section's holder would wait for peers that cannot enter"
                ),
            ));
        }
        let mut step = parse_step(Pos::of(node), &node.value, &[], devices)?;
        if let Some(w) = node.value.get("when").filter(|w| !w.is_null()) {
            step.guards.push(Guard::When(When::parse(step.at, w)?));
        }
        match step.device.as_deref() {
            None => {
                return Err(invalid(
                    step.at,
                    format!("steps[{n}] (`{}`): every step in a criticalSection needs a `device`, `{owner}`", step.tool),
                ));
            }
            Some(d) if d != owner => {
                return Err(invalid(
                    step.at,
                    format!(
                        "steps[{n}] (`{}`): device `{d}` differs from the criticalSection's device `{owner}`: put it in a step of its own",
                        step.tool
                    ),
                ));
            }
            Some(_) => {}
        }
        out.push(step);
    }
    Ok(out)
}

#[cfg(test)]
#[path = "plan/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "plan/cond_tests.rs"]
mod cond_tests;

#[cfg(test)]
#[path = "plan/include_tests.rs"]
mod include_tests;
