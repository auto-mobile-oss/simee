//! Advisory placeholder findings: a repeat, props or state placeholder in a field that does not
//! bind it is reported by path, never refused.

use serde_json::{Value, json};
use simee_prototype::placeholders::{Findings, MAX_FINDINGS, lint};
use simee_prototype::{ValidationOptions, validate_value};

fn spec(root: Value, extra: Value) -> Value {
    let mut spec = json!({"id": "p", "window": {"placement": {"type": "fullscreen"}}, "state": {"count": 0}, "root": root});
    for (key, value) in extra.as_object().into_iter().flatten() {
        spec[key] = value.clone();
    }
    validate_value(&spec, &ValidationOptions::default()).unwrap_or_else(|e| panic!("{} {}", e.path, e.message));
    spec
}

fn repeating(child: Value) -> Value {
    json!({"type": "column", "repeat": {"as": "item", "items": [{"name": "a"}, {"name": "b"}]}, "children": [child]})
}

fn found(findings: &Findings) -> Vec<(&str, &str)> {
    findings.findings.iter().map(|f| (f.path.as_str(), f.placeholder.as_str())).collect()
}

#[test]
fn an_item_field_and_index_in_unbound_fields_are_reported_by_path() {
    let spec = spec(
        repeating(json!({"type": "row", "children": [
            {"type": "checkbox", "stateKey": "on", "label": "{item.name}"},
            {"type": "switch", "stateKey": "on", "label": "#{index}"},
            {"type": "textField", "stateKey": "count", "placeholder": "{item.name}"}
        ]})),
        json!({"state": {"count": "", "on": false}}),
    );
    let result = lint(&spec);
    assert_eq!(
        found(&result),
        vec![
            ("root.children[0].children[0].label", "{item.name}"),
            ("root.children[0].children[1].label", "{index}"),
            ("root.children[0].children[2].placeholder", "{item.name}"),
        ]
    );
    assert_eq!(result.total, 3);
    assert!(result.findings[0].detail.starts_with("checkbox.label does not bind repeat placeholders"), "{}", result.findings[0].detail);
    assert!(result.findings[1].detail.starts_with("switch.label "));
    assert!(result.findings[2].detail.starts_with("textField.placeholder "));
}

#[test]
fn a_row_chip_and_badge_bind_their_item_and_index() {
    let spec = spec(
        repeating(json!({"type": "row", "children": [
            {"type": "chip", "label": "Like {item.name}"},
            {"type": "badge", "text": "#{index}"}
        ]})),
        json!({}),
    );
    assert_eq!(found(&lint(&spec)), vec![]);
}

#[test]
fn props_and_state_keys_in_unbound_fields_are_reported() {
    let spec = spec(
        json!({"type": "column", "children": [
            {"type": "chip", "label": "{props.title}"},
            {"type": "badge", "text": "{count}"}
        ]}),
        json!({}),
    );
    let result = lint(&spec);
    assert_eq!(found(&result), vec![("root.children[0].label", "{props.title}"), ("root.children[1].text", "{count}")]);
    assert!(result.findings[0].detail.contains("props"), "{}", result.findings[0].detail);
    assert!(result.findings[1].detail.contains("state placeholders"), "{}", result.findings[1].detail);
}

#[test]
fn fields_that_bind_and_text_that_is_not_a_placeholder_are_not_reported() {
    let spec = spec(
        repeating(json!({"type": "row", "children": [
            {"type": "text", "text": "{item.name} {index}"},
            {"type": "button", "label": "{item.name}"},
            {"type": "chip", "label": "{missing} {data:/x} {item.name"},
            {"type": "badge", "text": "plain"}
        ]})),
        json!({}),
    );
    assert_eq!(found(&lint(&spec)), vec![]);
}

#[test]
fn an_index_or_item_outside_a_repeat_is_plain_text() {
    let spec = spec(
        json!({"type": "column", "children": [
            {"type": "chip", "label": "{item.name} {index}"}
        ]}),
        json!({}),
    );
    assert_eq!(found(&lint(&spec)), vec![]);
}

#[test]
fn a_nested_repeat_reports_the_outer_alias_too() {
    let inner = json!({"type": "column", "repeat": {"as": "cell", "items": {"field": "cells"}}, "children": [
        {"type": "textField", "stateKey": "q", "placeholder": "{row.name} {outerIndex} {cell.v}"}
    ]});
    let outer = json!({"type": "column", "repeat": {"as": "row", "items": [{"name": "r", "cells": [{"v": 1}]}]}, "children": [inner]});
    let result = lint(&spec(outer, json!({"state": {"q": ""}})));
    let tokens: Vec<&str> = result.findings.iter().map(|f| f.placeholder.as_str()).collect();
    assert_eq!(tokens, vec!["{row.name}", "{outerIndex}", "{cell.v}"]);
}

#[test]
fn findings_are_capped_with_the_total() {
    let children: Vec<Value> =
        (0..60).map(|i| json!({"type": "textField", "stateKey": "q", "placeholder": format!("{{item.name}} {i}")})).collect();
    let spec = spec(
        json!({"type": "column", "repeat": {"as": "item", "items": [{"name": "a"}]}, "children": children}),
        json!({"state": {"q": ""}}),
    );
    let result = lint(&spec);
    assert_eq!((result.findings.len(), result.total), (MAX_FINDINGS, 60));
}

#[test]
fn a_spec_with_components_is_unchecked() {
    // The host validator doesn't take `components`, so the lint is asked about the raw spec.
    let spec = json!({"id": "p", "components": {"c": {"root": {"type": "chip", "label": "{props.x}"}}}, "root": {"type": "spacer"}});
    let result = lint(&spec);
    assert_eq!((result.findings.len(), result.unchecked), (0, Some("components")));
}
