//! Evaluating a gym task's checks (#2563, design: `docs/research/agent-gym.md`): what each check
//! kind expects of what its read-only method answered, and the score of a set of them.
//!
//! Nothing here reads a device. `sim-api`'s `gym_check` calls the existing methods and hands each
//! answer to the function for its kind, so the verdicts are the same wherever the answer came from
//! and a test drives every kind with a literal.

use regex::Regex;
use serde_json::{Value, json};

use super::task::{AnswerCheck, Check, DbCheck, FileCheck, ForegroundCheck, LogCheck, NetworkCheck, ObserveCheck, PrefsCheck};

/// How one check ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Pass,
    /// Read fine, and the device isn't in the state the check expects.
    Fail,
    /// The state couldn't be read (no such app, a method refused): not a verdict on the agent, but
    /// it earns no credit.
    Error,
    /// A `judge` check: an LLM's to run, so it is reported apart and not scored.
    Judge,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Pass => "pass",
            Status::Fail => "fail",
            Status::Error => "error",
            Status::Judge => "judge",
        }
    }
}

/// What a kind's function says about one answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    pub passed: bool,
    /// One line: what was expected and what was found.
    pub detail: String,
    /// The value the check compared, for a failure to be read from.
    pub observed: Value,
}

impl Verdict {
    fn pass(detail: impl Into<String>, observed: Value) -> Verdict {
        Verdict { passed: true, detail: detail.into(), observed }
    }

    fn fail(detail: impl Into<String>, observed: Value) -> Verdict {
        Verdict { passed: false, detail: detail.into(), observed }
    }
}

/// One check's result, as `gym_check` reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckResult {
    pub index: usize,
    pub kind: &'static str,
    pub status: Status,
    pub detail: String,
    pub observed: Value,
    /// The path that answered: `native`, `stock`, or `root` for a `db` read through root.
    pub via: Option<String>,
}

impl CheckResult {
    pub fn from_verdict(index: usize, check: &Check, v: Verdict) -> CheckResult {
        let status = if v.passed { Status::Pass } else { Status::Fail };
        CheckResult { index, kind: check.kind(), status, detail: v.detail, observed: v.observed, via: None }
    }

    /// The check's state couldn't be read.
    pub fn error(index: usize, check: &Check, why: impl Into<String>) -> CheckResult {
        CheckResult { index, kind: check.kind(), status: Status::Error, detail: why.into(), observed: Value::Null, via: None }
    }

    pub fn judge(index: usize, check: &Check) -> CheckResult {
        CheckResult {
            index,
            kind: check.kind(),
            status: Status::Judge,
            detail: "an LLM judge's to run: reported apart, not scored".into(),
            observed: Value::Null,
            via: None,
        }
    }

    pub fn to_json(&self) -> Value {
        let mut v = json!({"index": self.index, "kind": self.kind, "status": self.status.as_str(),
            "passed": self.status == Status::Pass, "detail": self.detail});
        if !self.observed.is_null() {
            v["observed"] = self.observed.clone();
        }
        if let Some(via) = &self.via {
            v["via"] = via.clone().into();
        }
        v
    }
}

/// The score of a set of results: the reward is the fraction passed, the evaluation metric the
/// whole-task `pass`.
#[derive(Debug, Clone, PartialEq)]
pub struct Score {
    pub passed: usize,
    pub failed: usize,
    pub errors: usize,
    /// Checks scored: every one but the `judge` checks.
    pub total: usize,
    pub judged: usize,
    /// `passed / total`, 0 when nothing was scored.
    pub score: f64,
    /// Every scored check passed, and there was at least one.
    pub pass: bool,
}

impl Score {
    pub fn of(results: &[CheckResult]) -> Score {
        let count = |s: Status| results.iter().filter(|r| r.status == s).count();
        let (passed, failed, errors, judged) = (count(Status::Pass), count(Status::Fail), count(Status::Error), count(Status::Judge));
        let total = passed + failed + errors;
        Score {
            passed,
            failed,
            errors,
            total,
            judged,
            score: if total == 0 { 0.0 } else { passed as f64 / total as f64 },
            pass: total > 0 && passed == total,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({"passed": self.passed, "failed": self.failed, "errors": self.errors, "total": self.total,
            "judged": self.judged, "score": self.score, "pass": self.pass})
    }
}

/// `expected` against `actual`: numbers by value, a string that reads as a number against that
/// number (a rendered parameter is always text), everything else as JSON.
pub fn same(expected: &Value, actual: &Value) -> bool {
    match (expected, actual) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::String(s), Value::Number(n)) | (Value::Number(n), Value::String(s)) => s.trim().parse::<f64>().ok() == n.as_f64(),
        (Value::Bool(b), Value::String(s)) | (Value::String(s), Value::Bool(b)) => s == if *b { "true" } else { "false" },
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same(x, y)),
        (Value::Object(a), Value::Object(b)) => a.len() == b.len() && a.iter().all(|(k, x)| b.get(k).is_some_and(|y| same(x, y))),
        (a, b) => a == b,
    }
}

/// `db_query`'s answer against the check's `expect`:
///
/// - `null`: the query returned no rows;
/// - a scalar: the first column of the first row;
/// - an array of scalars: the first row;
/// - an array of arrays: every row, in order.
pub fn eval_db(c: &DbCheck, answer: &Value) -> Verdict {
    let rows = answer["rows"].as_array().cloned().unwrap_or_default();
    let observed = json!({"columns": answer["columns"], "rows": rows});
    let ok = match &c.expect {
        Value::Null => rows.is_empty(),
        Value::Array(want) if want.iter().all(Value::is_array) => same(&c.expect, &Value::Array(rows.clone())),
        Value::Array(_) => rows.first().is_some_and(|r| same(&c.expect, r)),
        scalar => rows.first().and_then(|r| r.as_array()).and_then(|r| r.first()).is_some_and(|v| same(scalar, v)),
    };
    let detail = format!("{}: expected {}, the query gave {}", c.path, c.expect, Value::Array(rows));
    if ok { Verdict::pass(detail, observed) } else { Verdict::fail(detail, observed) }
}

/// `prefs_read`'s answer: each store as `{store, values: {key: {type, value}}}`. The key is looked
/// for in `file`'s store, or in every store when none is named; its `value` is the one compared.
pub fn eval_prefs(c: &PrefsCheck, answer: &Value) -> Verdict {
    let stores = answer.as_array().cloned().unwrap_or_default();
    let named = |s: &Value| {
        let name = s["store"].as_str().unwrap_or_default();
        c.file.as_deref().is_none_or(|f| name == f || name.strip_suffix(".xml") == Some(f) || f.strip_suffix(".xml") == Some(name))
    };
    let found: Vec<&Value> = stores.iter().filter(|s| named(s)).filter_map(|s| s["values"].get(&c.key)).collect();
    let Some(first) = found.first() else {
        let where_ = c.file.as_deref().map_or("any store".to_owned(), |f| format!("store `{f}`"));
        return Verdict::fail(format!("`{}` isn't set in {where_}", c.key), Value::Null);
    };
    let ok = found.iter().any(|v| same(&c.expect, &v["value"]));
    let detail = format!("`{}`: expected {}, found {}", c.key, c.expect, first["value"]);
    let observed = first["value"].clone();
    if ok { Verdict::pass(detail, observed) } else { Verdict::fail(detail, observed) }
}

/// `read`'s answer for the file: it exists, and holds `contains` when the check says so. A file
/// that isn't text is searched as bytes, so `contains` finds a marker in a binary file too.
pub fn eval_file(c: &FileCheck, answer: &Value) -> Verdict {
    let text = answer["text"].as_str();
    let Some(want) = &c.contains else {
        return Verdict::pass(format!("{} exists ({} bytes)", c.path, answer["bytes"]), json!({"bytes": answer["bytes"]}));
    };
    let hit = match text {
        Some(t) => t.contains(want.as_str()),
        None => answer["base64"].as_str().is_some_and(|b| contains_bytes(b, want)),
    };
    let detail = format!("{} {} `{want}`", c.path, if hit { "holds" } else { "doesn't hold" });
    let observed = json!({"bytes": answer["bytes"]});
    if hit { Verdict::pass(detail, observed) } else { Verdict::fail(detail, observed) }
}

fn contains_bytes(b64: &str, needle: &str) -> bool {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .is_ok_and(|bytes| !needle.is_empty() && bytes.windows(needle.len()).any(|w| w == needle.as_bytes()))
}

/// An observe frame: some node on screen shows `text` (its label, value or native text) and/or
/// `content_desc` (its label or native description), each equal as a whole. Both given: one node
/// has to show both.
///
/// Deliberately not AutoMobile's resolver (#4459): this is a judge, not a lookup. A task file
/// states the exact string a finished screen shows, and matching by contains or ignoring case would
/// pass a screen that shows something else ("Wi-Fi settings" for "Wi-Fi"). It also checks the frame
/// as a whole, so it sees nodes off screen, which a person can't.
pub fn eval_observe(c: &ObserveCheck, frame: &Value) -> Verdict {
    let mut nodes = Vec::new();
    for w in frame["windows"].as_array().into_iter().flatten() {
        collect(&w["root"], &mut nodes);
    }
    let shows = |n: &Value, want: &Option<String>, labels: &[&str], native: &[&str]| match want {
        None => true,
        Some(w) => labels.iter().any(|k| n[*k].as_str() == Some(w)) || native.iter().any(|k| n["native"][*k].as_str() == Some(w)),
    };
    let hit = nodes
        .iter()
        .find(|n| shows(n, &c.text, &["label", "value"], &["text"]) && shows(n, &c.content_desc, &["label"], &["desc", "content_desc"]));
    let want = match (&c.text, &c.content_desc) {
        (Some(t), Some(d)) => format!("text `{t}` and content description `{d}`"),
        (Some(t), None) => format!("text `{t}`"),
        (None, Some(d)) => format!("content description `{d}`"),
        (None, None) => String::new(),
    };
    match hit {
        Some(n) => Verdict::pass(format!("a node shows {want}"), json!({"id": n["id"], "role": n["role"]})),
        None => Verdict::fail(format!("no node on screen shows {want} ({} nodes read)", nodes.len()), Value::Null),
    }
}

fn collect<'a>(node: &'a Value, out: &mut Vec<&'a Value>) {
    if !node.is_object() {
        return;
    }
    out.push(node);
    for c in node["children"].as_array().into_iter().flatten() {
        collect(c, out);
    }
}

/// `foreground`'s answer: the app in front is `bundle_id`, and its activity `activity` when given
/// (a short `.Main` matches the fully qualified `com.example.Main`).
pub fn eval_foreground(c: &ForegroundCheck, answer: &Value) -> Verdict {
    let observed = json!({"bundle_id": answer["bundle_id"], "activity": answer["activity"]});
    let app = answer["bundle_id"].as_str();
    let activity_ok = match (&c.activity, answer["activity"].as_str()) {
        (None, _) => true,
        (Some(want), Some(have)) => {
            have == want || (want.starts_with('.') && have.ends_with(want.as_str())) || have.ends_with(&format!(".{want}"))
        }
        (Some(_), None) => false,
    };
    let ok = app == Some(c.bundle_id.as_str()) && activity_ok;
    let detail = format!(
        "in front: {}{}, expected {}{}",
        app.unwrap_or("nothing"),
        answer["activity"].as_str().map(|a| format!(" / {a}")).unwrap_or_default(),
        c.bundle_id,
        c.activity.as_deref().map(|a| format!(" / {a}")).unwrap_or_default()
    );
    if ok { Verdict::pass(detail, observed) } else { Verdict::fail(detail, observed) }
}

/// `logs`' lines: one matches the regular expression `pattern` (and holds `tag`, when given). An
/// invalid pattern fails the check with its error: a task bug, found by the first run.
pub fn eval_log(c: &LogCheck, answer: &Value) -> Verdict {
    let re = match Regex::new(&c.pattern) {
        Ok(re) => re,
        Err(e) => return Verdict::fail(format!("`pattern` isn't a regular expression: {e}"), Value::Null),
    };
    let lines: Vec<&str> = match answer {
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        other => other["lines"].as_array().into_iter().flatten().filter_map(Value::as_str).collect(),
    };
    let hit = lines.iter().find(|l| re.is_match(l) && c.tag.as_deref().is_none_or(|t| l.contains(t)));
    match hit {
        Some(l) => Verdict::pass(format!("a log line matches `{}`", c.pattern), json!(l)),
        None => Verdict::fail(format!("no log line of {} matches `{}`", lines.len(), c.pattern), Value::Null),
    }
}

/// `network_flows`' flows: one went to `host` (and used `method`, and asked for `path`, minus its
/// query, when given; a `path` ending in `*` is a prefix).
pub fn eval_network(c: &NetworkCheck, answer: &Value) -> Verdict {
    let flows = answer.as_array().cloned().unwrap_or_default();
    let path_ok = |f: &Value| match &c.path {
        None => true,
        Some(want) => {
            let have = f["path"].as_str().or_else(|| f["url"].as_str().and_then(url_path)).unwrap_or_default();
            let have = have.split('?').next().unwrap_or_default();
            match want.strip_suffix('*') {
                Some(prefix) => have.starts_with(prefix),
                None => have == want,
            }
        }
    };
    let hit = flows.iter().find(|f| {
        f["host"].as_str().is_some_and(|h| h.eq_ignore_ascii_case(&c.host))
            && c.method.as_deref().is_none_or(|m| f["method"].as_str().is_some_and(|h| h.eq_ignore_ascii_case(m)))
            && path_ok(f)
    });
    let want = format!("{} {}{}", c.method.as_deref().unwrap_or("any"), c.host, c.path.as_deref().unwrap_or(""));
    match hit {
        Some(f) => {
            Verdict::pass(format!("a flow went to {want}"), json!({"method": f["method"], "host": f["host"], "status": f["status"]}))
        }
        None => Verdict::fail(format!("no flow of {} went to {want}", flows.len()), Value::Null),
    }
}

fn url_path(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    Some(rest.find('/').map_or("/", |i| &rest[i..]))
}

/// The agent's final text, `equals` (after trimming both ends) or `matches` (a regular expression).
pub fn eval_answer(c: &AnswerCheck, answer: Option<&str>) -> Verdict {
    let Some(text) = answer else {
        return Verdict::fail("the agent gave no answer (`answer` wasn't passed)", Value::Null);
    };
    let ok = match (&c.equals, &c.matches) {
        (Some(want), _) => text.trim() == want.trim(),
        (None, Some(re)) => match Regex::new(re) {
            Ok(re) => re.is_match(text),
            Err(e) => return Verdict::fail(format!("`matches` isn't a regular expression: {e}"), Value::Null),
        },
        (None, None) => false,
    };
    let want = c
        .equals
        .as_deref()
        .map(|e| format!("`{e}`"))
        .or_else(|| c.matches.as_deref().map(|m| format!("a match of `{m}`")))
        .unwrap_or_default();
    let detail = format!("the answer `{text}` {} {want}", if ok { "is" } else { "isn't" });
    if ok { Verdict::pass(detail, json!(text)) } else { Verdict::fail(detail, json!(text)) }
}

#[cfg(test)]
#[path = "check_tests.rs"]
mod tests;
