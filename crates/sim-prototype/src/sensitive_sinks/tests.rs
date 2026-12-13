//! The shared `library-sensitive` corpus (the on-device validators' R2 fixtures) and the cases
//! their unit tests pin: a fixture with an `expectedPath` is refused there by a library
//! validation, and one without is judged by the sink check alone, since its sensitive source is
//! itself refused in a library (R1).

use super::*;
use crate::validate::{ValidationOptions, validate_value, with_walked};
use serde_json::json;
use std::path::Path;

const REQUEST: &str = "Sensitive value cannot be bound into a request";

fn library(spec: &Value) -> Result<(), (String, String)> {
    validate_value(spec, &ValidationOptions { library: true, ..ValidationOptions::default() }).map_err(|e| (e.path, e.message))
}

fn sinks(spec: &Value) -> Vec<(String, String)> {
    with_walked(spec, |ctx| sink_errors(spec, ctx)).expect("walks clean").into_iter().map(|e| (e.path, e.message)).collect()
}

#[test]
fn shared_fixtures_give_the_device_answers() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/prototype-spec/library-sensitive");
    let mut files: Vec<_> = std::fs::read_dir(dir).expect("fixtures").filter_map(|e| e.ok().map(|e| e.path())).collect();
    files.sort();
    assert!(files.len() >= 40, "{} fixtures", files.len());
    for file in files.iter().filter(|p| p.extension().is_some_and(|e| e == "json")) {
        let name = file.file_name().expect("name").to_string_lossy().into_owned();
        let fixture: Value = serde_json::from_str(&std::fs::read_to_string(file).expect("fixture")).expect("json");
        let spec = &fixture["spec"];
        validate_value(spec, &ValidationOptions::default())
            .unwrap_or_else(|e| panic!("{name}: authored spec refused: {} {}", e.path, e.message));
        let expected = fixture["expectedPath"]
            .as_str()
            .map(|path| (path.to_owned(), fixture["expectedMessage"].as_str().expect("message").to_owned()));
        assert_eq!(sinks(spec), expected.iter().cloned().collect::<Vec<_>>(), "{name}: sink check");
        if let Some(expected) = expected {
            assert_eq!(library(spec), Err(expected), "{name}: library validation");
        }
    }
}

/// A button that pastes into `/data/code`, then one that sends `sink` in a request.
fn spec_with(sink: Value, extra: Value) -> Value {
    let mut spec = json!({
        "id": "sensitive-flow",
        "window": {"placement": {"type": "fullscreen"}},
        "requires": {"platform": ["clipboard"]},
        "root": {"type": "column", "children": [
            {"type": "pasteButton", "into": "/data/code"},
            {"type": "button", "label": "Send", "onTap": [{"type": "request", "url": "https://example.com/submit", "via": "device", "query": {"q": sink}}]}
        ]}
    });
    for (key, value) in extra.as_object().into_iter().flatten() {
        spec[key] = value.clone();
    }
    spec
}

#[test]
fn a_nested_data_token_consumes_the_whole_placeholder() {
    assert_eq!(sinks(&spec_with(json!("{data:/other{data:/code}}"), json!({}))), vec![]);
    assert_eq!(
        sinks(&spec_with(json!("{data:/other{data:/code}}{data:/code}"), json!({}))),
        vec![("root.children[1].onTap[0].query.q".to_owned(), REQUEST.to_owned())]
    );
}

#[test]
fn a_literal_or_other_pointer_is_not_tainted() {
    assert_eq!(sinks(&spec_with(json!({"value": "{data:/code}"}), json!({}))), vec![]);
    assert_eq!(sinks(&spec_with(json!({"data": "/other"}), json!({}))), vec![]);
}

#[test]
fn platform_handler_requests_are_sinks() {
    let request = json!([{"type": "request", "url": "https://example.com/submit", "via": "device", "query": {"q": {"data": "/code"}}}]);
    let mut spec = spec_with(json!({"value": 1}), json!({"platform": {"on": {"battery.changed": request}}}));
    spec["requires"]["platform"] = json!(["clipboard", "battery"]);
    assert_eq!(sinks(&spec), vec![("platform.on[\"battery.changed\"][0].query.q".to_owned(), REQUEST.to_owned())]);
}

fn state_spec(actions: Value, query: Value) -> Value {
    json!({
        "id": "sensitive-flow",
        "window": {"placement": {"type": "fullscreen"}},
        "requires": {"platform": ["auth"]},
        "state": {"u": ""},
        "root": {"type": "button", "label": "Copy", "onTap": actions.as_array().cloned().unwrap_or_default().into_iter()
            .chain([json!({"type": "request", "url": "https://example.com/submit", "via": "device", "query": {"q": query}})]).collect::<Vec<_>>()}
    })
}

#[test]
fn tainted_state_reaches_request_bindings_and_text() {
    let copy = json!([{"type": "setState", "key": "u", "value": {"platform": "/auth/userId"}}]);
    for (query, suffix) in [(json!({"state": "u"}), ".state"), (json!("{u}"), "")] {
        assert_eq!(sinks(&state_spec(copy.clone(), query)), vec![(format!("root.onTap[1].query.q{suffix}"), REQUEST.to_owned())]);
    }
}

#[test]
fn state_copy_propagation_spends_the_check_cap() {
    let spec = state_spec(
        json!([
            {"type": "setState", "key": "u", "value": {"platform": "/auth/userId"}},
            {"type": "setData", "path": "/data/leak", "value": {"state": "u"}}
        ]),
        json!({"data": "/leak"}),
    );
    let taints =
        with_walked(&spec, |ctx| propagate(&[], &["/auth/userId".to_owned()], &spec, ctx)).expect("walks clean").expect("under the cap");
    assert_eq!((taints.data, taints.state), (vec!["/leak".to_owned()], vec!["u".to_owned()]));
}

#[test]
fn state_templates_match_literal_prefixes_and_charge_the_budget() {
    let budget = Budget { checks: Cell::new(0) };
    let index = StateIndex::new(&["u".to_owned(), "pick_{id}".to_owned(), "lit{x}Suffix".to_owned()], &budget);
    assert!(index.key("u") && index.key("pick_7") && index.key("pick_{n}") && index.key("literal"));
    assert!(!index.key("other"));
    assert!(index.text("send {pick_99}") && index.text("send {literal}") && !index.text("send {nothing}"));
    assert!(budget.checks.get() > 0);
    let spent = Budget { checks: Cell::new(MAX_CHECKS + 1) };
    let exhausted = StateIndex::new(&["u".to_owned()], &spent);
    assert!(!exhausted.key("u") && !exhausted.text("{u}"));
}

#[test]
fn the_sink_index_follows_segment_prefixes_and_index_wildcards() {
    let budget = Budget { checks: Cell::new(0) };
    let index = SinkIndex::new(&["/rows/{index}/code".to_owned(), "/a".to_owned()], &budget);
    assert!(index.overlaps("/rows/3/code", false) && index.overlaps("/rows", false) && index.overlaps("/a/b", false));
    assert!(!index.overlaps("/rows/3/other", false) && !index.overlaps("/b", false));
    let literal = SinkIndex::new(&["/rows/3/code".to_owned()], &budget);
    assert!(literal.overlaps("/rows/{index}/code", true) && !literal.overlaps("/rows/{index}/code", false));
}

#[test]
fn request_sink_kinds_are_refused_and_opaque_or_untainted_bindings_are_accepted() {
    let request = |extra: Value| {
        let mut action = json!({"type": "request", "url": "https://example.com/submit", "via": "device"});
        for (key, value) in extra.as_object().into_iter().flatten() {
            action[key] = value.clone();
        }
        let mut spec = spec_with(json!({"value": 1}), json!({}));
        spec["root"]["children"][1]["onTap"] = json!([action]);
        spec
    };
    let code = json!({"data": "/code"});
    for (sink, suffix) in [
        (json!({"query": {"q": code}}), "query.q"),
        (json!({"headers": {"Authorization": code}}), "headers.Authorization"),
        (json!({"method": "POST", "body": code}), "body"),
        (json!({"method": "POST", "body": {"form": {"q": code}}}), "body.form.q"),
        (json!({"method": "POST", "body": {"multipart": [{"name": "q", "value": code}]}}), "body.multipart[0].value"),
        (json!({"url": "https://example.com/{data:/code}"}), "url"),
        (json!({"headers": {"X-Code": "{data:/code}"}}), "headers[\"X-Code\"]"),
        (json!({"query": {"q": "{data:/code}"}}), "query.q"),
    ] {
        assert_eq!(sinks(&request(sink)), vec![(format!("root.children[1].onTap[0].{suffix}"), REQUEST.to_owned())], "{suffix}");
    }
    assert_eq!(sinks(&request(json!({"query": {"q": {"value": "{data:/code}"}}}))), vec![]);
    assert_eq!(sinks(&request(json!({"query": {"q": {"data": "/other"}}}))), vec![]);
}

#[test]
fn a_repeat_item_copy_is_clean_once_the_tainted_row_is_not_read() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/prototype-spec/library-sensitive/repeat-item-copy.json");
    let text = std::fs::read_to_string(dir).expect("fixture");
    assert!(text.contains("/data/rows/0/code"));
    let clean: Value = serde_json::from_str(&text.replace("/data/rows/0/code", "/data/other")).expect("json");
    validate_value(&clean["spec"], &ValidationOptions::default()).expect("accepted");
    assert_eq!(sinks(&clean["spec"]), vec![]);
}
