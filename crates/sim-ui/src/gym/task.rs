//! A gym task: the YAML a task author writes (`docs/gym.md`), parsed and validated without a device.
//!
//! Syntax and unknown-key errors carry the position serde-saphyr reports; a semantic error (a
//! check with two kinds, a placeholder naming no parameter) carries the position of the YAML node
//! it is about.

use std::collections::BTreeMap;
use std::fmt;

use serde::Deserialize;
use serde_json::{Map, Value};
use serde_saphyr::Spanned;

use sim_core::form_factor::{FormFactor, Kind};
use sim_core::platform::Platform;

/// The most words a `sentence` draws, parameters a task declares, values a `choice` lists and checks
/// a task has. A task file is data from outside; these keep one line from making generation or
/// evaluation allocate without bound.
pub const MAX_WORDS: u32 = 100;
pub const MAX_PARAMS: usize = 64;
pub const MAX_CHOICES: usize = 1000;
pub const MAX_CHECKS: usize = 100;

/// A parse or validation failure, with the 1-based position it is about (0 when unknown).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskError {
    pub line: u32,
    pub column: u32,
    pub message: String,
}

impl fmt::Display for TaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 { f.write_str(&self.message) } else { write!(f, "{}:{}: {}", self.line, self.column, self.message) }
    }
}

impl std::error::Error for TaskError {}

/// The broker's requirement model, as far as a task states it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requirements {
    pub platform: Option<Platform>,
    pub api: Option<u32>,
    pub form_factor: Option<FormFactor>,
}

/// How a parameter's value is drawn from the episode's seed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ParamSpec {
    /// A name with a phone number: `{p}` is the name, `{p.phone}` the number.
    PersonName,
    /// Lowercase words, a count in `words: [min, max]` (default 3 to 8).
    Sentence {
        #[serde(default = "default_words")]
        words: [u32; 2],
    },
    /// An integer in `range: [lo, hi]`, both ends included.
    Int { range: [i64; 2] },
    /// One of `values`.
    Choice { values: Vec<String> },
}

fn default_words() -> [u32; 2] {
    [3, 8]
}

/// Where an episode's device starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Base {
    Golden,
    Snapshot(String),
    Current,
}

/// A fixture step: one method call, run before the agent starts. The plan format (#2467) will
/// run these through the dispatcher; until then a step is the method name and its arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub method: String,
    pub args: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fixture {
    pub base: Base,
    /// `app_import` bundles.
    pub apps: Vec<String>,
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    pub steps: u32,
    pub seconds: u32,
}

/// The first rung of the broker's reset ladder (`docs/design/session-broker.md`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reset {
    #[default]
    Journal,
    CleanApps,
    Baseline,
    Destroy,
}

/// `select count(*) …` against an app database; the first column of the first row is compared.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DbCheck {
    pub bundle_id: String,
    pub path: String,
    pub sql: String,
    #[serde(default)]
    pub params: Vec<Value>,
    pub expect: Value,
}

/// One preference key of an app (SharedPreferences file or defaults domain).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrefsCheck {
    pub bundle_id: String,
    pub file: Option<String>,
    pub key: String,
    pub expect: Value,
}

/// A file in an app's container: it exists, and optionally holds `contains`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileCheck {
    pub bundle_id: String,
    pub path: String,
    pub contains: Option<String>,
}

/// A node on screen whose text or description contains the given text.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObserveCheck {
    pub text: Option<String>,
    pub content_desc: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForegroundCheck {
    pub bundle_id: String,
    pub activity: Option<String>,
}

/// A log line matching the regex, logged since the episode started.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogCheck {
    pub pattern: String,
    pub tag: Option<String>,
}

/// A request the app made: host, and optionally method and path.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkCheck {
    pub host: String,
    pub method: Option<String>,
    pub path: Option<String>,
}

/// The agent's final answer: `equals` (ignoring case and surrounding space) or `matches` (a regex).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnswerCheck {
    pub equals: Option<String>,
    pub matches: Option<String>,
}

/// An LLM rubric; scored in its own column, never mixed with the deterministic checks.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JudgeCheck {
    pub rubric: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Check {
    Db(DbCheck),
    Prefs(PrefsCheck),
    File(FileCheck),
    Observe(ObserveCheck),
    Foreground(ForegroundCheck),
    Log(LogCheck),
    Network(NetworkCheck),
    Answer(AnswerCheck),
    Judge(JudgeCheck),
}

impl Check {
    /// The key a task file writes it under.
    pub fn kind(&self) -> &'static str {
        match self {
            Check::Db(_) => "db",
            Check::Prefs(_) => "prefs",
            Check::File(_) => "file",
            Check::Observe(_) => "observe",
            Check::Foreground(_) => "foreground",
            Check::Log(_) => "log",
            Check::Network(_) => "network",
            Check::Answer(_) => "answer",
            Check::Judge(_) => "judge",
        }
    }

    /// The check as `{kind: {…}}` JSON, the shape `gym_check` takes and reports.
    pub fn to_json(&self) -> Value {
        let body = match self {
            Check::Db(c) => serde_json::json!({"bundle_id": c.bundle_id, "path": c.path,
                "sql": c.sql, "params": c.params, "expect": c.expect}),
            Check::Prefs(c) => serde_json::json!({"bundle_id": c.bundle_id, "file": c.file,
                "key": c.key, "expect": c.expect}),
            Check::File(c) => serde_json::json!({"bundle_id": c.bundle_id, "path": c.path,
                "contains": c.contains}),
            Check::Observe(c) => serde_json::json!({"text": c.text, "content_desc": c.content_desc}),
            Check::Foreground(c) => {
                serde_json::json!({"bundle_id": c.bundle_id, "activity": c.activity})
            }
            Check::Log(c) => serde_json::json!({"pattern": c.pattern, "tag": c.tag}),
            Check::Network(c) => {
                serde_json::json!({"host": c.host, "method": c.method, "path": c.path})
            }
            Check::Answer(c) => serde_json::json!({"equals": c.equals, "matches": c.matches}),
            Check::Judge(c) => serde_json::json!({"rubric": c.rubric}),
        };
        let mut body = body;
        if let Value::Object(m) = &mut body {
            m.retain(|_, v| !v.is_null());
        }
        let mut out = Map::new();
        out.insert(self.kind().to_string(), body);
        Value::Object(out)
    }

    /// Parse one `{kind: {…}}` object (a task's check, or `gym_check`'s argument).
    pub fn from_json(v: &Value) -> Result<Check, String> {
        let Value::Object(m) = v else {
            return Err("a check is an object with one key, its kind".into());
        };
        let mut entries = m.iter();
        let (Some((kind, body)), None) = (entries.next(), entries.next()) else {
            return Err("a check has exactly one key, its kind".into());
        };
        fn de<T: serde::de::DeserializeOwned>(kind: &str, body: &Value) -> Result<T, String> {
            serde_json::from_value(body.clone()).map_err(|e| format!("{kind} check: {e}"))
        }
        Ok(match kind.as_str() {
            "db" => Check::Db(de(kind, body)?),
            "prefs" => Check::Prefs(de(kind, body)?),
            "file" => Check::File(de(kind, body)?),
            "observe" => Check::Observe(de(kind, body)?),
            "foreground" => Check::Foreground(de(kind, body)?),
            "log" => Check::Log(de(kind, body)?),
            "network" => Check::Network(de(kind, body)?),
            "answer" => Check::Answer(de(kind, body)?),
            "judge" => Check::Judge(de(kind, body)?),
            other => {
                return Err(format!(
                    "unknown check kind `{other}` (db, prefs, file, observe, foreground, log, \
                     network, answer, judge)"
                ));
            }
        })
        .and_then(|c| c.validate().map(|()| c))
    }

    fn validate(&self) -> Result<(), String> {
        match self {
            Check::Observe(c) if c.text.is_none() && c.content_desc.is_none() => Err("observe check needs `text` or `content_desc`".into()),
            Check::Answer(c) if c.equals.is_none() == c.matches.is_none() => {
                Err("answer check needs exactly one of `equals` and `matches`".into())
            }
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Task {
    pub id: String,
    pub platforms: Vec<Platform>,
    pub requirements: Requirements,
    pub params: BTreeMap<String, ParamSpec>,
    /// The goal template; `render` it with the episode's parameters.
    pub goal: String,
    pub fixture: Fixture,
    pub budget: Budget,
    pub success: Vec<Check>,
    pub precondition: Vec<Check>,
    pub reset: Reset,
}

type Node = Spanned<BTreeMap<String, Value>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    id: Spanned<String>,
    platforms: Spanned<Vec<Platform>>,
    #[serde(default)]
    requirements: Option<Spanned<Requirements>>,
    #[serde(default)]
    params: BTreeMap<String, ParamSpec>,
    goal: Spanned<String>,
    #[serde(default)]
    fixture: RawFixture,
    budget: Budget,
    success: Spanned<Vec<Node>>,
    #[serde(default)]
    precondition: Vec<Node>,
    reset: Option<Reset>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawFixture {
    base: Option<Spanned<String>>,
    #[serde(default)]
    apps: Vec<String>,
    #[serde(default)]
    steps: Vec<Node>,
}

fn at<T>(s: &Spanned<T>, message: impl Into<String>) -> TaskError {
    TaskError { line: s.referenced.line() as u32, column: s.referenced.column() as u32, message: message.into() }
}

impl Task {
    /// Parse and validate a task file.
    pub fn parse(yaml: &str) -> Result<Task, TaskError> {
        let raw: Raw = serde_saphyr::from_str(yaml).map_err(|e| {
            let (line, column) = e.location().map_or((0, 0), |l| (l.line() as u32, l.column() as u32));
            TaskError { line, column, message: e.to_string() }
        })?;
        raw.finish()
    }
}

impl Raw {
    fn finish(self) -> Result<Task, TaskError> {
        let id = &self.id.value;
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-') {
            return Err(at(&self.id, "id is lowercase letters, digits, `_` and `-`"));
        }
        if self.platforms.value.is_empty() {
            return Err(at(&self.platforms, "a task names at least one platform"));
        }
        // Each platform the task names must have a device of the form factor it asks for
        // (phone unless `requirements` says), as `Kind::new` explains.
        let requirements = self.requirements.as_ref().map(|r| r.value.clone()).unwrap_or_default();
        let form_factor = requirements.form_factor.unwrap_or(FormFactor::Phone);
        for platform in &self.platforms.value {
            if let Err(e) = Kind::new(*platform, form_factor) {
                return Err(match &self.requirements {
                    Some(r) => at(r, e.to_string()),
                    None => at(&self.platforms, e.to_string()),
                });
            }
        }
        if let (Some(p), Some(r)) = (requirements.platform, &self.requirements)
            && !self.platforms.value.contains(&p)
        {
            return Err(at(r, format!("requirements name {}, which `platforms` doesn't list", p.as_str())));
        }
        if self.budget.steps == 0 || self.budget.seconds == 0 {
            return Err(at(&self.goal, "budget steps and seconds must be above zero"));
        }
        if self.params.len() > MAX_PARAMS {
            return Err(at(&self.goal, format!("a task declares at most {MAX_PARAMS} parameters")));
        }
        for (name, spec) in &self.params {
            if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return Err(at(&self.goal, format!("parameter name `{name}` is letters, digits and `_`")));
            }
            validate_spec(name, spec).map_err(|m| at(&self.goal, m))?;
        }
        let params = &self.params;
        check_placeholders(&self.goal.value, params).map_err(|m| at(&self.goal, m))?;

        let base = match self.fixture.base.as_ref().map(|b| b.value.as_str()) {
            None | Some("golden") => Base::Golden,
            Some("current") => Base::Current,
            Some(s) => match s.strip_prefix("snapshot:") {
                Some(n) if !n.is_empty() => Base::Snapshot(n.to_string()),
                _ => {
                    let b = self.fixture.base.as_ref().expect("matched Some");
                    return Err(at(b, format!("base `{s}` is golden, current or snapshot:<name>")));
                }
            },
        };
        for a in &self.fixture.apps {
            check_placeholders(a, params).map_err(|m| at(&self.goal, m))?;
        }
        let mut steps = Vec::new();
        for node in &self.fixture.steps {
            let mut args: Map<String, Value> = node.value.clone().into_iter().collect();
            let Some(Value::String(method)) = args.remove("method") else {
                return Err(at(node, "a fixture step has a `method` string"));
            };
            walk_strings(&Value::Object(args.clone()), &mut |s| check_placeholders(s, params)).map_err(|m| at(node, m))?;
            steps.push(Step { method, args });
        }

        let parse_checks = |nodes: &[Node]| -> Result<Vec<Check>, TaskError> {
            nodes
                .iter()
                .map(|n| {
                    let obj: Map<String, Value> = n.value.clone().into_iter().collect();
                    let check = Check::from_json(&Value::Object(obj.clone())).map_err(|m| at(n, m))?;
                    walk_strings(&Value::Object(obj), &mut |s| check_placeholders(s, params)).map_err(|m| at(n, m))?;
                    Ok(check)
                })
                .collect()
        };
        if self.success.value.is_empty() {
            return Err(at(&self.success, "a task has at least one success check"));
        }
        if self.success.value.len() + self.precondition.len() > MAX_CHECKS {
            return Err(at(&self.success, format!("a task has at most {MAX_CHECKS} checks")));
        }
        let success = parse_checks(&self.success.value)?;
        let precondition = parse_checks(&self.precondition)?;

        Ok(Task {
            id: self.id.value,
            platforms: self.platforms.value,
            requirements,
            params: self.params,
            goal: self.goal.value,
            fixture: Fixture { base, apps: self.fixture.apps, steps },
            budget: self.budget,
            success,
            precondition,
            reset: self.reset.unwrap_or_default(),
        })
    }
}

fn validate_spec(name: &str, spec: &ParamSpec) -> Result<(), String> {
    match spec {
        ParamSpec::Sentence { words } if words[1] > MAX_WORDS => Err(format!("parameter `{name}`: words has at most {MAX_WORDS} words")),
        ParamSpec::Sentence { words } if words[0] == 0 || words[0] > words[1] => {
            Err(format!("parameter `{name}`: words is [min, max] with 1 <= min <= max"))
        }
        ParamSpec::Int { range } if range[0] > range[1] => Err(format!("parameter `{name}`: range is [lo, hi] with lo <= hi")),
        ParamSpec::Choice { values } if values.is_empty() || values.len() > MAX_CHOICES => {
            Err(format!("parameter `{name}`: choice has 1 to {MAX_CHOICES} values"))
        }
        _ => Ok(()),
    }
}

fn walk_strings(v: &Value, f: &mut dyn FnMut(&str) -> Result<(), String>) -> Result<(), String> {
    match v {
        Value::String(s) => f(s),
        Value::Array(a) => a.iter().try_for_each(|x| walk_strings(x, f)),
        Value::Object(m) => m.values().try_for_each(|x| walk_strings(x, f)),
        _ => Ok(()),
    }
}

/// One `{name}` or `{name.field}` in a template; `{{` and `}}` are literal braces.
fn placeholders(template: &str) -> Result<Vec<(usize, usize, &str)>, String> {
    let b = template.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        match b[i] {
            b'{' if b.get(i + 1) == Some(&b'{') => i += 2,
            b'}' if b.get(i + 1) == Some(&b'}') => i += 2,
            b'{' => {
                let end = match template[i + 1..].find(['{', '}']) {
                    Some(n) if b[i + 1 + n] == b'}' => n + 1,
                    _ => return Err(format!("unterminated `{{` in `{template}`")),
                };
                out.push((i, i + end + 1, &template[i + 1..i + end]));
                i += end + 1;
            }
            b'}' => return Err(format!("unmatched `}}` in `{template}` (write `}}}}` for a brace)")),
            _ => i += 1,
        }
    }
    Ok(out)
}

fn field_ok(spec: &ParamSpec, field: Option<&str>) -> bool {
    matches!((spec, field), (_, None) | (ParamSpec::PersonName, Some("name" | "phone")))
}

fn check_placeholders(template: &str, params: &BTreeMap<String, ParamSpec>) -> Result<(), String> {
    for (_, _, key) in placeholders(template)? {
        let (name, field) = match key.split_once('.') {
            Some((n, f)) => (n, Some(f)),
            None => (key, None),
        };
        let Some(spec) = params.get(name) else {
            return Err(format!("`{{{key}}}` names no parameter"));
        };
        if !field_ok(spec, field) {
            return Err(format!("`{{{key}}}`: parameter `{name}` has no such field"));
        }
    }
    Ok(())
}

/// The values one episode's seed drew for a task's parameters.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Params {
    values: BTreeMap<String, BTreeMap<String, String>>,
}

impl Params {
    /// Draw every parameter from `seed`. The same task and seed always give the same values, in
    /// any process: the generator is a fixed one (SplitMix64) over fixed word lists.
    pub fn generate(task: &Task, seed: u64) -> Params {
        let mut values = BTreeMap::new();
        // Each parameter gets its own stream, so adding one doesn't change the others.
        for (name, spec) in &task.params {
            let mut rng = SplitMix64(seed ^ fnv1a(name));
            let mut v = BTreeMap::new();
            match spec {
                ParamSpec::PersonName => {
                    let first = rng.pick(FIRST);
                    let last = rng.pick(LAST);
                    v.insert(String::new(), format!("{first} {last}"));
                    v.insert("name".into(), format!("{first} {last}"));
                    v.insert("phone".into(), format!("+1555{:07}", rng.below(10_000_000)));
                }
                ParamSpec::Sentence { words } => {
                    let n = words[0] as u64 + rng.below((words[1] - words[0]) as u64 + 1);
                    let s: Vec<&str> = (0..n).map(|_| rng.pick(WORDS)).collect();
                    v.insert(String::new(), s.join(" "));
                }
                ParamSpec::Int { range } => {
                    let span = (range[1] as i128 - range[0] as i128 + 1) as u128;
                    let n = range[0] as i128 + (rng.next() as u128 % span) as i128;
                    v.insert(String::new(), n.to_string());
                }
                ParamSpec::Choice { values } => {
                    v.insert(String::new(), values[rng.below(values.len() as u64) as usize].clone());
                }
            }
            values.insert(name.clone(), v);
        }
        Params { values }
    }

    /// Params as `to_json` recorded them: `name` for a parameter's text, `name.field` for a
    /// person's `name` and `phone`. A replayed episode renders exactly what the first did.
    pub fn from_texts<'a>(texts: impl IntoIterator<Item = (&'a str, &'a str)>) -> Params {
        let mut values: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        for (key, text) in texts {
            let (name, field) = key.split_once('.').unwrap_or((key, ""));
            values.entry(name.to_string()).or_default().insert(field.to_string(), text.to_string());
        }
        Params { values }
    }

    /// [`from_texts`](Params::from_texts) over a recorded `to_json` object; `None` when it isn't
    /// an object of strings.
    pub fn from_json(v: &Value) -> Option<Params> {
        let m = v.as_object()?;
        let texts: Vec<(&str, &str)> = m.iter().map(|(k, v)| v.as_str().map(|t| (k.as_str(), t))).collect::<Option<_>>()?;
        Some(Params::from_texts(texts))
    }

    /// `{name}` as the text of every parameter, with a person's fields as `name.field`: what an
    /// episode's result records so a failure replays exactly.
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        for (name, fields) in &self.values {
            for (f, v) in fields {
                let key = if f.is_empty() { name.clone() } else { format!("{name}.{f}") };
                out.insert(key, Value::String(v.clone()));
            }
        }
        Value::Object(out)
    }

    fn lookup(&self, key: &str) -> Option<&str> {
        let (name, field) = key.split_once('.').unwrap_or((key, ""));
        self.values.get(name)?.get(field).map(String::as_str)
    }

    /// Replace each `{name}` and `{name.field}`; `{{` and `}}` become single braces.
    pub fn render(&self, template: &str) -> Result<String, String> {
        let mut out = String::new();
        let mut last = 0;
        for (start, end, key) in placeholders(template)? {
            out.push_str(&unescape(&template[last..start]));
            out.push_str(self.lookup(key).ok_or_else(|| format!("`{{{key}}}` names no parameter"))?);
            last = end;
        }
        out.push_str(&unescape(&template[last..]));
        Ok(out)
    }

    /// `render` every string inside a JSON value.
    pub fn render_value(&self, v: &Value) -> Result<Value, String> {
        Ok(match v {
            Value::String(s) => Value::String(self.render(s)?),
            Value::Array(a) => Value::Array(a.iter().map(|x| self.render_value(x)).collect::<Result<_, _>>()?),
            Value::Object(m) => {
                Value::Object(m.iter().map(|(k, x)| Ok((k.clone(), self.render_value(x)?))).collect::<Result<_, String>>()?)
            }
            other => other.clone(),
        })
    }
}

fn unescape(s: &str) -> String {
    s.replace("{{", "{").replace("}}", "}")
}

fn fnv1a(s: &str) -> u64 {
    s.bytes().fold(0xcbf29ce484222325, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.below(list.len() as u64) as usize]
    }
}

const FIRST: &[&str] = &["Alice", "Bruno", "Chen", "Dana", "Elif", "Farid", "Greta", "Hugo", "Imani", "Jonas", "Keiko", "Lena"];
const LAST: &[&str] = &["Moreno", "Okafor", "Lindqvist", "Tanaka", "Haddad", "Novak", "Silva", "Brennan", "Kowalski", "Mehta"];
const WORDS: &[&str] = &[
    "running", "late", "meet", "tomorrow", "coffee", "lunch", "call", "back", "soon", "thanks", "see", "you", "at", "noon", "bring",
    "umbrella", "dinner", "tonight", "ready", "now", "later", "sounds", "good", "today",
];

#[cfg(test)]
#[path = "task_tests.rs"]
mod tests;
