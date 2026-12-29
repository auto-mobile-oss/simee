//! Run parameters where text is not enough (#5124).
//!
//! [`Plan::fill_typed`] gives a value that is only a placeholder (`x: ${x}`) the number, `true` or `false`,
//! or word of its parameter, under the keys whose value has to be one before a step can be mapped.
//! Every other string keeps its `${name}` until the step runs, so typed text and secrets reach a
//! record as the plan wrote them.
//!
//! [`mark`] and [`unmark`] let a plan be read whose placeholder stands bare inside `{...}` or
//! `[...]`, where YAML takes the placeholder's own braces for its brackets.

use std::collections::BTreeMap;

use serde_json::{Map, Number, Value};

use super::{MAX_RETRIES, Plan, Step};

/// Keys that hold a number, in a step, its selectors or its expectations.
const NUMBERS: &[&str] = &[
    "x",
    "y",
    "deviceCount",
    "duration",
    "durationMs",
    "index",
    "maxScrolls",
    "maxSwipes",
    "maxTime",
    "maxUnchangedSwipes",
    "scale",
    "timeout",
    "timeoutMs",
];

/// Keys that hold `true` or `false`.
const FLAGS: &[&str] = &[
    "autoTarget",
    "caseSensitive",
    "clear",
    "clearAppData",
    "clearText",
    "coldBoot",
    "ensureChecked",
    "ensureTap",
    "exactText",
    "lockOrientation",
    "preTapStability",
    "retryIfNoChange",
    "sibling",
];

/// Keys whose word decides which calls a step becomes.
const WORDS: &[&str] = &["action", "button", "coordinateSpace", "direction", "gestureType", "imeAction", "orientation"];

/// Whether `s` is one placeholder and nothing else.
pub(super) fn is_placeholder(s: &str) -> bool {
    s.strip_prefix("${").and_then(|n| n.strip_suffix('}')).is_some_and(|n| !n.is_empty() && !n.contains(['{', '}']))
}

/// The parameter `s` names, when `s` is one placeholder and nothing else.
fn whole<'a>(s: &str, params: &'a BTreeMap<String, String>) -> Option<&'a str> {
    let name = s.strip_prefix("${")?.strip_suffix('}')?;
    params.get(name).map(String::as_str)
}

fn typed(key: &str, s: &str, params: &BTreeMap<String, String>) -> Option<Value> {
    let v = whole(s, params)?;
    if NUMBERS.contains(&key) {
        v.trim().parse::<Number>().ok().map(Value::Number)
    } else if FLAGS.contains(&key) {
        v.trim().parse().ok().map(Value::Bool)
    } else {
        WORDS.contains(&key).then(|| v.into())
    }
}

fn fill_map(m: &mut Map<String, Value>, params: &BTreeMap<String, String>) {
    for (k, v) in m {
        match v {
            Value::String(s) => {
                if let Some(t) = typed(k, s, params) {
                    *v = t;
                }
            }
            other => fill_value(other, params),
        }
    }
}

fn fill_value(v: &mut Value, params: &BTreeMap<String, String>) {
    match v {
        Value::Object(o) => fill_map(o, params),
        Value::Array(a) => a.iter_mut().for_each(|x| fill_value(x, params)),
        _ => {}
    }
}

/// Fill the typed placeholders of `s` and its nested steps. One whose parameter is unknown, or isn't
/// of the key's type, stays as written and is reported where it always was.
pub(super) fn fill_step(s: &mut Step, params: &BTreeMap<String, String>) {
    fill_map(&mut s.params, params);
    let (optional, retries) = (&mut s.optional, &mut s.retries);
    s.late.retain(|key, written| {
        let value = whole(written, params).map(str::trim);
        let set = match *key {
            "optional" => value.and_then(|v| v.parse().ok()).map(|v| *optional = v),
            _ => value.and_then(|v| v.parse::<u32>().ok()).filter(|n| *n <= MAX_RETRIES).map(|n| *retries = n),
        };
        set.is_none()
    });
    s.expectations.iter_mut().for_each(|e| fill_value(e, params));
    s.nested.iter_mut().for_each(|n| fill_step(n, params));
}

impl Plan {
    /// Give each number, flag and mode that is only a `${name}` its value from `params`, before the
    /// plan is mapped.
    pub fn fill_typed(&mut self, params: &BTreeMap<String, String>) {
        if !params.is_empty() {
            self.steps.iter_mut().for_each(|s| fill_step(s, params));
        }
    }
}

/// Stand-ins for `${` and `}`, as many characters as they replace so positions hold: private use
/// characters, which YAML takes in a plain word anywhere.
const OPEN: &str = "\u{E0F0}\u{E0F1}";
const CLOSE: char = '\u{E0F2}';

/// `yaml` with the braces of each `${name}` replaced; `None` when it has none, or has a stand-in already.
pub(super) fn mark(yaml: &str) -> Option<String> {
    if yaml.contains(OPEN) || yaml.contains(CLOSE) {
        return None;
    }
    let mut out = String::with_capacity(yaml.len());
    let mut rest = yaml;
    let mut any = false;
    while let Some(i) = rest.find("${") {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 2..];
        match tail.find(['{', '}', '\n']) {
            Some(j) if j > 0 && tail[j..].starts_with('}') => {
                out.push_str(OPEN);
                out.push_str(&tail[..j]);
                out.push(CLOSE);
                rest = &tail[j + 1..];
                any = true;
            }
            _ => {
                out.push_str("${");
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    any.then_some(out)
}

/// A string read from marked YAML, as the plan wrote it.
pub(super) fn unmark(s: &mut String) {
    if s.contains(OPEN) || s.contains(CLOSE) {
        *s = s.replace(OPEN, "${").replace(CLOSE, "}");
    }
}

/// [`unmark`] for every string and key of a value.
pub(super) fn unmark_value(v: &mut Value) {
    match v {
        Value::String(s) => unmark(s),
        Value::Array(a) => a.iter_mut().for_each(unmark_value),
        Value::Object(o) => {
            *o = std::mem::take(o)
                .into_iter()
                .map(|(mut k, mut x)| {
                    unmark(&mut k);
                    unmark_value(&mut x);
                    (k, x)
                })
                .collect();
        }
        _ => {}
    }
}
