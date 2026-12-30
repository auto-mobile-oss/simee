//! Advisory placeholder findings: a `{item.x}`, `{index}`, `{props.x}` or `{key}` in a display
//! field that does not bind it, so the device draws it as written (`textField.placeholder`,
//! `checkbox.label`, state in a `chip.label`). The lint reads a spec that validation accepted, reports each by JSON
//! path with the reason and never refuses it (the `placeholderFindings` of a `show` answer, at
//! most [`MAX_FINDINGS`], with `total` when capped).
//!
//! Which fields bind is the bindable-field scan's answer (`fields.rs`, ported from AutoMobile's
//! `mapBindableFields`): a display string (the contract's `stringFields`) it never visits as text
//! does not bind. Widening what binds is a separate change. A spec that declares `components`
//! answers `unchecked: "components"`, as the accessibility lint does, since component expansion is
//! not ported and the findings are paths in the expanded spec.

use crate::repeat::{RepeatData, applicable, key_scopes};
use crate::template::state_key;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashSet;

/// The most findings a result lists.
pub const MAX_FINDINGS: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// The field's path in the spec, as validation errors spell it.
    pub path: String,
    /// The placeholder as authored, braces included.
    pub placeholder: String,
    pub detail: String,
}

/// A lint result: the findings capped at [`MAX_FINDINGS`], how many there were before the cap, and
/// what was not checked.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Findings {
    pub findings: Vec<Finding>,
    pub total: usize,
    /// Set when part of the spec is beyond the lint (`"components"`): then there are no findings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unchecked: Option<&'static str>,
}

/// The `{...}` placeholders of a text, by the plain scan every host uses: an inner text up to the
/// next `}` with no `{` in it.
fn placeholders(text: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut open = None;
    for (at, c) in text.char_indices() {
        match (c, open) {
            ('{', _) => open = Some(at),
            ('}', Some(start)) => {
                found.push(&text[start..=at]);
                open = None;
            }
            _ => {}
        }
    }
    found
}

/// What a placeholder is where it does not bind, by the repeat scopes around its field.
fn kind(inner: &str, aliases: &[&str], indexes: bool, spec: &Value) -> Option<&'static str> {
    if indexes && (inner == "index" || inner == "outerIndex") {
        return Some("repeat");
    }
    if let Some((owner, name)) = inner.split_once('.')
        && state_key(name)
    {
        if aliases.contains(&owner) {
            return Some("repeat");
        }
        if owner == "props" {
            return Some("props");
        }
    }
    spec.get("state").and_then(|s| s.get(inner)).is_some().then_some("state").filter(|_| state_key(inner))
}

fn reason(kind: &str, field: &str) -> String {
    match kind {
        "repeat" => format!(
            "{field} does not bind repeat placeholders, so it is drawn as written; use a field that does, such as text.text or button.label"
        ),
        "props" => format!("{field} does not bind props: only a component's own fields do, so it is drawn as written"),
        _ => format!(
            "{field} does not bind state placeholders, so it is drawn as written; use a field that does, such as text.text or button.label"
        ),
    }
}

/// The `<type>.<member>` a path names (`chip.label` for `root.children[2].label`).
fn field_name(spec: &Value, path: &str) -> String {
    let at = path.rfind('.').unwrap_or(0);
    let (node, member) = (&path[..at], &path[at + 1..]);
    let mut kind = crate::semantic::walk_nodes(spec)
        .into_iter()
        .find(|(_, p)| p == node)
        .and_then(|(n, _)| n.get("type")?.as_str().map(str::to_owned));
    // A member of a nested object (`semantics.label`) names the node it hangs from.
    if kind.is_none() {
        kind = crate::semantic::walk_nodes(spec)
            .into_iter()
            .find(|(_, p)| node.starts_with(p.as_str()))
            .and_then(|(n, _)| n.get("type")?.as_str().map(str::to_owned));
    }
    format!("{}.{member}", kind.unwrap_or_else(|| "node".into()))
}

/// Every placeholder that cannot bind, in tree order, for a validated spec.
pub fn lint(spec: &Value) -> Findings {
    if spec.get("components").is_some_and(|c| !c.is_null() && c.as_object().is_none_or(|map| !map.is_empty())) {
        return Findings { unchecked: Some("components"), ..Findings::default() };
    }
    let mut bound = HashSet::new();
    crate::fields::spec_fields(spec, &mut |_, path, kind| {
        if kind == "text" {
            bound.insert(path.to_owned());
        }
    });
    let data = RepeatData::new(spec, crate::contract::contract().limits.count("MAX_PROTOTYPE_LIST_ITEMS"));
    let scopes = key_scopes(spec, &data);
    let mut findings = Vec::new();
    for (path, text) in crate::gates::text_fields(&crate::tree::Tree::new(spec)) {
        if !text.contains('{') {
            continue;
        }
        let mut rows_only = false;
        if bound.contains(&path) {
            // A chip's label and a badge's text bind a row's values, not state or props.
            rows_only = matches!(field_name(spec, &path).as_str(), "chip.label" | "badge.text");
            if !rows_only {
                continue;
            }
        }
        let around = applicable(&scopes, &path);
        let aliases: Vec<&str> =
            around.iter().flat_map(|s| [Some(s.binding.alias.as_str()), s.binding.outer_alias.as_deref()]).flatten().collect();
        let mut seen = HashSet::new();
        for token in placeholders(text) {
            let Some(kind) = kind(&token[1..token.len() - 1], &aliases, !around.is_empty(), spec) else { continue };
            if rows_only && kind == "repeat" {
                continue;
            }
            if seen.insert(token) {
                findings.push(Finding {
                    path: path.clone(),
                    placeholder: token.to_owned(),
                    detail: reason(kind, &field_name(spec, &path)),
                });
            }
        }
    }
    let total = findings.len();
    findings.truncate(MAX_FINDINGS);
    Findings { findings, total, unchecked: None }
}
