//! Template placeholders as AutoMobile's `prototypeTemplate.ts` scans them: `{alias.field}`,
//! `{index}` and, inside a nested repeat, `{outerAlias.field}` and `{outerIndex}`, found by the
//! plain scan every host uses, and bound to one item's values.

use serde_json::{Map, Value};

pub(crate) type Raw = Map<String, Value>;

/// The placeholders a repeat binds: `{alias.field}`, `{index}`, and inside a nested repeat
/// `{outerAlias.field}` and `{outerIndex}`.
#[derive(Clone)]
pub(crate) struct Binding {
    pub alias: String,
    pub index: bool,
    pub outer_alias: Option<String>,
}

pub(crate) enum Segment {
    Literal(char),
    Index,
    Field(String),
}

pub(crate) fn state_key(name: &str) -> bool {
    crate::contract::contract().pattern_matches("stateKey", name)
}

fn token(inner: &str, binding: &Binding) -> Option<Segment> {
    if binding.index && inner == "index" {
        return Some(Segment::Index);
    }
    if let Some(outer) = &binding.outer_alias {
        if inner == "outerIndex" {
            return Some(Segment::Field("$outerIndex".into()));
        }
        if let Some(name) = inner.strip_prefix(outer.as_str()).and_then(|rest| rest.strip_prefix('.')) {
            return state_key(name).then(|| Segment::Field(format!("outer.{name}")));
        }
    }
    let name = inner.strip_prefix(binding.alias.as_str())?.strip_prefix('.')?;
    let fits = if binding.alias == "route" { crate::contract::contract().pattern_matches("pathKey", name) } else { state_key(name) };
    fits.then(|| Segment::Field(name.to_owned()))
}

/// The text's placeholders by the plain scan every host uses; other characters stay literal.
pub(crate) fn segments(text: &str, binding: &Binding) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut cursor = 0;
    while let Some(c) = text[cursor..].chars().next() {
        if c == '{'
            && let Some(close) = text[cursor + 1..].find('}')
            && let Some(found) = token(&text[cursor + 1..cursor + 1 + close], binding)
        {
            out.push(found);
            cursor += close + 2;
            continue;
        }
        out.push(Segment::Literal(c));
        cursor += c.len_utf8();
    }
    out
}

pub(crate) fn has_placeholder(text: &str, binding: &Binding) -> bool {
    segments(text, binding).iter().any(|s| !matches!(s, Segment::Literal(_)))
}

pub(crate) fn field_references(text: &str, binding: &Binding) -> Vec<String> {
    segments(text, binding).into_iter().filter_map(|s| if let Segment::Field(name) = s { Some(name) } else { None }).collect()
}

pub(crate) fn route_binding() -> Binding {
    Binding { alias: "route".into(), index: false, outer_alias: None }
}

/// JavaScript's `String(x)`, with integers written out in full as devices render them.
pub(crate) fn render_scalar(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".into(),
        Value::Number(n) => match (n.as_i64(), n.as_u64(), n.as_f64()) {
            (Some(i), _, _) => i.to_string(),
            (_, Some(u), _) => u.to_string(),
            (_, _, Some(f)) if f.fract() == 0.0 => format!("{f:.0}"),
            _ => n.to_string(),
        },
        Value::Array(items) => {
            items.iter().map(|v| if v.is_null() { String::new() } else { render_scalar(v) }).collect::<Vec<_>>().join(",")
        }
        Value::Object(_) => "[object Object]".into(),
    }
}

/// `renderScalar` of a member that may be missing (`String(undefined)`).
pub(crate) fn render_member(value: Option<&Value>) -> String {
    value.map_or_else(|| "undefined".into(), render_scalar)
}

/// The text with one item's placeholders bound; unknown fields stay as written.
pub(crate) fn bind_text(text: &str, binding: &Binding, item: &Raw, index: usize) -> String {
    segments(text, binding)
        .into_iter()
        .map(|segment| match segment {
            Segment::Literal(c) => c.to_string(),
            Segment::Index => index.to_string(),
            Segment::Field(name) => item.get(&name).map_or_else(|| format!("{{{}.{name}}}", binding.alias), render_scalar),
        })
        .collect()
}
